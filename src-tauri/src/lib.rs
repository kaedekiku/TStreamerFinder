#[cfg(feature = "autostart")]
mod autostart;
mod db;
mod engine;
mod settings;
mod similar;
mod twitch;
mod util;
mod winstate;

use crate::engine::{emit_status, matches, AppState, Ctx};
use crate::settings::{Game, Settings};
use crate::util::{log, now};
use serde::Serialize;
use std::sync::{Arc, Mutex};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};

type St<'a> = State<'a, Arc<AppState>>;

#[derive(Serialize)]
struct StreamItem {
    user_id: String,
    user_login: String,
    user_name: String,
    game_id: String,
    game_name: String,
    title: String,
    tags: Vec<String>,
    viewer_count: u32,
    started_at: String,
    language: String,
    thumbnail: String,
    liked: bool,
    is_new: bool,
    followed: bool,
    fav_category: bool,
    seen_sessions: i64,
    opened_count: i64,
    usual_slot: Option<String>,
    /// 「似ている順」のときだけ: ♥ の配信者と何が似ているか
    similar: Option<String>,
}

#[derive(Serialize)]
struct StreamPage {
    total: usize,
    items: Vec<StreamItem>,
    /// 「似ている順」を選んだが ♥ の配信者がいないとき true(画面に案内を出す)
    no_liked: bool,
}

/// 「除外するジャンル」に新しく入ったものに、登録の日時を付ける。
/// 前から入っていたものは前の日時を引き継ぐ(画面から送られる値に日時が無くても消えないように)。
fn stamp_excluded(prev: &[Game], next: &mut [Game], t: i64) {
    for g in next.iter_mut() {
        match prev.iter().find(|p| p.id == g.id) {
            Some(p) => g.added_at = p.added_at,
            None => g.added_at = t,
        }
    }
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        // 隠したまま起動したときは、ここで初めて、覚えていた最大化を当てる
        if let Some(t) = app.try_state::<winstate::Tracker>() {
            t.apply_maximize(&w);
        }
        let _ = w.set_focus();
    }
}

#[tauri::command(async)]
fn get_status(app: AppHandle, state: St) -> engine::Status {
    emit_status(&app, &state);
    state
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .status
        .clone()
}

#[tauri::command(async)]
fn get_settings(state: St) -> Settings {
    state.settings()
}

#[tauri::command(async)]
fn save_settings(app: AppHandle, state: St, settings: Settings) -> Result<Settings, String> {
    let mut s = settings.normalize();
    {
        let cur = state
            .settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        stamp_excluded(&cur.excluded_games, &mut s.excluded_games, now());
    }
    settings::save(&state.settings_path(), &s)?;
    let (crawl_changed, turned_on, changed) = {
        let mut cur = state
            .settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let crawl_changed = cur.crawl_key() != s.crawl_key();
        let turned_on = !cur.auto_scan && s.auto_scan;
        let changed = cur.interval_min != s.interval_min
            || cur.live_slow != s.live_slow
            || cur.live_interval_min != s.live_interval_min
            || cur.auto_scan != s.auto_scan;
        *cur = s.clone();
        (crawl_changed, turned_on, changed)
    };
    if turned_on || (crawl_changed && s.auto_scan) {
        // 自動更新をオンにしたとき、またはオンのあいだに取得する中身が変わったときは、すぐ取り直す
        state.request_scan();
    } else if crawl_changed {
        // 自動更新がオフのあいだは勝手に取得しない。画面で「更新」を促すだけにする
        state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .status
            .needs_refresh = true;
        engine::emit_status(&app, &state);
    } else if changed {
        state.wake.notify_one();
    }
    let _ = app.emit("streams-updated", ());
    Ok(s)
}

#[tauri::command]
fn scan_now(state: St) {
    state.request_scan();
}

#[tauri::command(async)]
fn get_streams(
    state: St,
    sort: String,
    offset: usize,
    limit: usize,
    query: Option<String>,
) -> StreamPage {
    let s = state.settings();
    let marks = state.db.marks();
    // 「似ている順」の材料は、inner のロックを取る前に DB から読む
    let scorer = (sort == "similar").then(|| similar::Scorer::new(&state.db.mark_profiles()));
    let no_liked = scorer.as_ref().map(|sc| !sc.has_liked()).unwrap_or(false);
    // 名前・タイトルでの絞り込み(一覧の表示だけ。通知の判断 matches には入れない)
    let words: Vec<String> = query
        .unwrap_or_default()
        .to_lowercase()
        .split_whitespace()
        .map(|w| w.to_string())
        .collect();
    let baseline = state.baseline_at();
    let day_ago = now() - 86400;
    let inner = state
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let ctx = Ctx {
        s: &s,
        marks: &marks,
        followed: &inner.followed,
    };
    let browse_game = inner.browse_game.clone();
    let browse_tag = inner.browse_tag.clone();
    let mut list: Vec<&twitch::HelixStream> =
        inner.latest.iter().filter(|st| matches(st, &ctx)).collect();
    // カテゴリ・タグから探しているときは、その対象だけに絞る(通常のフィルターと併用)
    if let Some(g) = &browse_game {
        list.retain(|st| st.game_id == g.id);
    }
    if let Some(t) = &browse_tag {
        list.retain(|st| engine::has_tag(st, t));
    }
    if !words.is_empty() {
        list.retain(|st| {
            let hay = format!("{}\n{}\n{}", st.user_name, st.user_login, st.title).to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        });
    }
    let fs = |id: &str| inner.first_seen.get(id).copied().unwrap_or(0);
    let liked = |id: &str| marks.get(id).copied().unwrap_or(0) > 0;
    let favcat = |st: &twitch::HelixStream| {
        s.followed_games.iter().any(|g| g.id == st.game_id)
            || st
                .tags
                .as_ref()
                .map(|ts| {
                    ts.iter()
                        .any(|t| s.followed_tags.iter().any(|ft| ft.eq_ignore_ascii_case(t)))
                })
                .unwrap_or(false)
    };
    // 「似ている順」(scorer があるのは、この並べ方を選んだときだけ)
    if let Some(sc) = scorer.as_ref() {
        let mut scored: Vec<(f64, &twitch::HelixStream)> =
            list.into_iter().map(|st| (sc.score(st), st)).collect();
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.1.viewer_count.cmp(&a.1.viewer_count))
                .then(a.1.user_login.cmp(&b.1.user_login))
        });
        list = scored.into_iter().map(|(_, st)| st).collect();
    } else {
        match sort.as_str() {
            "viewers_desc" => list.sort_by(|a, b| b.viewer_count.cmp(&a.viewer_count)),
            "viewers_asc" => list.sort_by(|a, b| a.viewer_count.cmp(&b.viewer_count)),
            "started" => list.sort_by(|a, b| b.started_at.cmp(&a.started_at)),
            "new" => list.sort_by(|a, b| {
                fs(&b.user_id)
                    .cmp(&fs(&a.user_id))
                    .then(b.viewer_count.cmp(&a.viewer_count))
            }),
            "random" => {
                // 乱数生成器は持たず、時刻を種にした xorshift で Fisher-Yates シャッフルする
                let mut seed = (now() as u64) ^ ((list.len() as u64) << 32) ^ 0x9e3779b97f4a7c15;
                for i in (1..list.len()).rev() {
                    seed ^= seed >> 12;
                    seed ^= seed << 25;
                    seed ^= seed >> 27;
                    let r = seed.wrapping_mul(0x2545F4914F6CDD1D);
                    let j = (r % (i as u64 + 1)) as usize;
                    list.swap(i, j);
                }
            }
            _ => list.sort_by(|a, b| {
                liked(&b.user_id)
                    .cmp(&liked(&a.user_id))
                    .then(favcat(b).cmp(&favcat(a)))
                    .then(b.viewer_count.cmp(&a.viewer_count))
                    .then(a.user_login.cmp(&b.user_login))
            }),
        }
    }
    let total = list.len();
    let page: Vec<twitch::HelixStream> = list
        .into_iter()
        .skip(offset)
        .take(limit.min(200))
        .cloned()
        .collect();
    let ids: Vec<String> = page.iter().map(|s| s.user_id.clone()).collect();
    let followed = inner.followed.clone();
    let first_seen = inner.first_seen.clone();
    drop(inner);
    let stats = state.db.channel_stats(&ids);
    let slots = state.db.usual_slots(&ids);
    let items = page
        .into_iter()
        .map(|st| {
            let (sessions, opened) = stats.get(&st.user_id).copied().unwrap_or((0, 0));
            let f = first_seen.get(&st.user_id).copied().unwrap_or(0);
            StreamItem {
                user_id: st.user_id.clone(),
                user_login: st.user_login.clone(),
                user_name: st.user_name.clone(),
                game_id: st.game_id.clone(),
                game_name: st.game_name.clone(),
                title: st.title.clone(),
                tags: st.tags.clone().unwrap_or_default(),
                viewer_count: st.viewer_count,
                started_at: st.started_at.clone(),
                language: st.language.clone(),
                // 画像のキャッシュキーは配信ごとに変える(取得のたびに変えるとブラウザが毎回取り直してしまう)
                thumbnail: format!(
                    "{}?t={}",
                    st.thumbnail_url
                        .replace("{width}", "320")
                        .replace("{height}", "180"),
                    st.started_at
                        .chars()
                        .filter(|c| c.is_ascii_digit())
                        .collect::<String>()
                ),
                liked: liked(&st.user_id),
                is_new: f > baseline && f > day_ago,
                followed: followed.contains(&st.user_id),
                fav_category: favcat(&st),
                seen_sessions: sessions,
                opened_count: opened,
                usual_slot: slots.get(&st.user_id).cloned(),
                similar: scorer.as_ref().and_then(|sc| sc.reason(&st)),
            }
        })
        .collect();
    StreamPage {
        total,
        items,
        no_liked,
    }
}

#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
fn set_mark(
    app: AppHandle,
    state: St,
    user_id: String,
    login: String,
    name: String,
    mark: i32,
    game_id: Option<String>,
    game_name: Option<String>,
    tags: Option<Vec<String>>,
) -> Result<(), String> {
    state.db.set_mark(
        &user_id,
        &login,
        &name,
        mark.clamp(-1, 1),
        now(),
        game_id.as_deref(),
        game_name.as_deref(),
        tags.as_deref(),
    )?;
    let _ = app.emit("streams-updated", ());
    Ok(())
}

#[tauri::command(async)]
fn list_marked(state: St, mark: i32) -> Vec<db::ChannelRow> {
    state.db.list_marked(mark)
}

#[tauri::command(async)]
fn exclude_game(app: AppHandle, state: St, id: String, name: String) -> Result<Settings, String> {
    let mut s = state.settings();
    if !s.excluded_games.iter().any(|g| g.id == id) {
        s.excluded_games.push(Game {
            id,
            name,
            added_at: now(),
        });
    }
    let s = s.normalize();
    settings::save(&state.settings_path(), &s)?;
    *state
        .settings
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = s.clone();
    let _ = app.emit("streams-updated", ());
    Ok(s)
}

#[tauri::command]
async fn search_categories(state: St<'_>, query: String) -> Result<serde_json::Value, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(serde_json::json!([]));
    }
    state.tw.search_categories(q).await
}

#[tauri::command]
async fn top_categories(state: St<'_>) -> Result<serde_json::Value, String> {
    state.tw.top_games().await
}

/// カテゴリ・タグから探す対象を設定する(どちらも None で解除)。表示だけの状態で、設定には保存しない。
#[tauri::command]
fn set_browse(
    app: AppHandle,
    state: St,
    game_id: Option<String>,
    game_name: Option<String>,
    tag: Option<String>,
) {
    {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.browse_game = game_id.map(|id| Game {
            id,
            name: game_name.unwrap_or_default(),
            added_at: 0,
        });
        inner.browse_tag = tag;
    }
    let _ = app.emit("streams-updated", ());
}

/// 今の候補でよく付いているタグ(多い順)。登録済みの「含む」「除外」タグは除く。
#[tauri::command(async)]
fn top_tags(state: St, limit: usize) -> Vec<(String, usize)> {
    let s = state.settings();
    let marks = state.db.marks();
    let inner = state
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let ctx = Ctx {
        s: &s,
        marks: &marks,
        followed: &inner.followed,
    };
    // 表記ゆれ(大文字小文字)はまとめ、最初に見た表記で出す
    let mut counts: std::collections::HashMap<String, (String, usize)> =
        std::collections::HashMap::new();
    for st in inner.latest.iter().filter(|st| matches(st, &ctx)) {
        for t in st.tags.as_deref().unwrap_or(&[]) {
            let e = counts
                .entry(t.to_lowercase())
                .or_insert_with(|| (t.clone(), 0));
            e.1 += 1;
        }
    }
    drop(inner);
    let known = |t: &str| {
        s.include_tags
            .iter()
            .chain(s.exclude_tags.iter())
            .any(|x| x.eq_ignore_ascii_case(t))
    };
    let mut v: Vec<(String, usize)> = counts.into_values().filter(|(t, _)| !known(t)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.truncate(limit.clamp(1, 200));
    v
}

#[derive(Serialize)]
struct StorageInfo {
    /// history.db と、その作業用ファイル(-wal, -shm)の合計バイト数
    history_bytes: u64,
    channels: i64,
    sessions: i64,
}

#[tauri::command(async)]
fn storage_info(state: St) -> StorageInfo {
    let size = |name: &str| {
        std::fs::metadata(state.data_dir.join(name))
            .map(|m| m.len())
            .unwrap_or(0)
    };
    let (channels, sessions) = state.db.counts();
    StorageInfo {
        history_bytes: size("history.db") + size("history.db-wal") + size("history.db-shm"),
        channels,
        sessions,
    }
}

/// 画面の中で起きたエラーを app.log に残す(長さは切り詰める)。
#[tauri::command]
fn ui_log(message: String) {
    let m: String = message
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect();
    log(&format!("画面: {m}"));
}

/// 自動起動の今の状態。この機能を入れずにビルドした版(配布物)では None を返し、画面は項目を出さない。
#[tauri::command(async)]
fn get_autostart() -> Option<bool> {
    #[cfg(feature = "autostart")]
    {
        Some(autostart::is_enabled())
    }
    #[cfg(not(feature = "autostart"))]
    {
        None
    }
}

#[tauri::command(async)]
fn set_autostart(enable: bool) -> Result<bool, String> {
    #[cfg(feature = "autostart")]
    {
        autostart::set(enable)?;
        log(if enable {
            "自動起動を登録しました"
        } else {
            "自動起動を外しました"
        });
        Ok(autostart::is_enabled())
    }
    #[cfg(not(feature = "autostart"))]
    {
        let _ = enable;
        Err("この版には、自動起動の機能がありません".into())
    }
}

#[derive(Serialize)]
struct SoundSlot {
    label: &'static str,
    file: &'static str,
    present: bool,
}

/// 通知の音声の枠と、音源が入っているか。
#[tauri::command(async)]
fn sound_slots(state: St) -> Vec<SoundSlot> {
    let dir = engine::sounds_dir(&state.data_dir);
    engine::Sound::ALL
        .iter()
        .map(|s| SoundSlot {
            label: s.label(),
            file: s.file_name(),
            present: dir.join(s.file_name()).is_file(),
        })
        .collect()
}

/// 音源を入れるフォルダ(data/sounds)を、エクスプローラーで開く。無ければ作る。
#[tauri::command(async)]
fn open_sounds_dir(app: AppHandle, state: St) -> Result<String, String> {
    use tauri_plugin_opener::OpenerExt;
    let dir = engine::sounds_dir(&state.data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("フォルダを作れませんでした: {e}"))?;
    let shown = dir.display().to_string();
    app.opener()
        .open_path(shown.clone(), None::<&str>)
        .map_err(|e| e.to_string())?;
    Ok(shown)
}

#[derive(Serialize)]
struct About {
    version: &'static str,
    license: &'static str,
    third_party: &'static str,
}

/// このアプリの版と、ライセンスの本文(本体と、使っているライブラリ)。
#[tauri::command(async)]
fn about() -> About {
    About {
        version: env!("CARGO_PKG_VERSION"),
        license: include_str!("../../LICENSE"),
        third_party: include_str!("../../THIRD_PARTY_LICENSES.txt"),
    }
}

#[derive(Serialize)]
struct History {
    channel: Option<db::ChannelRow>,
    sessions: Vec<db::SessionRow>,
    hours: Vec<i64>,
    weekdays: Vec<i64>,
}

#[tauri::command(async)]
fn channel_history(state: St, user_id: String) -> History {
    let sessions = state.db.sessions(&user_id, 200);
    match state.db.channel(&user_id) {
        Some((ch, hours, weekdays)) => History {
            channel: Some(ch),
            sessions,
            hours,
            weekdays,
        },
        None => History {
            channel: None,
            sessions,
            hours: vec![0; 24],
            weekdays: vec![0; 7],
        },
    }
}

#[tauri::command]
fn test_notification(state: St) {
    engine::toast(
        "配信者さがし: 通知のテスト".into(),
        "この通知が見えていれば、配信開始の通知も届きます。".into(),
    );
    // テストでは、音声のオン/オフ設定に関わらず確認のため鳴らす
    engine::play_sound(&state.data_dir, engine::Sound::Test);
}

#[tauri::command(async)]
fn open_channel(app: AppHandle, state: St, user_id: String, login: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    if login.is_empty()
        || login.len() > 40
        || !login.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err("チャンネル名が正しくありません".into());
    }
    state.db.note_opened(&user_id);
    app.opener()
        .open_url(format!("https://www.twitch.tv/{login}"), None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn start_login(app: AppHandle, state: St<'_>) -> Result<twitch::DeviceStart, String> {
    use tauri_plugin_opener::OpenerExt;
    let ds = state.tw.start_device().await?;
    if ds.verification_uri.starts_with("https://www.twitch.tv/")
        || ds.verification_uri.starts_with("https://id.twitch.tv/")
    {
        let _ = app
            .opener()
            .open_url(ds.verification_uri.clone(), None::<&str>);
    }
    let st = state.inner().clone();
    let app2 = app.clone();
    let ds2 = ds.clone();
    tauri::async_runtime::spawn(async move {
        match st.tw.poll_device(&ds2).await {
            Ok(()) => {
                {
                    let mut inner = st
                        .inner
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    inner.followed_at = 0;
                }
                let _ = app2.emit("login-result", serde_json::json!({"ok": true}));
                st.request_scan();
            }
            Err(e) => {
                log(&e);
                let _ = app2.emit(
                    "login-result",
                    serde_json::json!({"ok": false, "message": e}),
                );
            }
        }
        let user = st.tw.user().await;
        {
            let mut inner = st
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.status.logged_in = user.is_some();
            inner.status.login = user.map(|u| u.1).unwrap_or_default();
        }
        emit_status(&app2, &st);
    });
    Ok(ds)
}

#[tauri::command]
async fn logout(app: AppHandle, state: St<'_>) -> Result<(), String> {
    if state.tw.no_login() {
        return Err("ログインなしで使っているあいだは、ログアウトはありません".into());
    }
    state.tw.logout().await;
    {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.status.logged_in = false;
        inner.status.login.clear();
        inner.followed.clear();
        inner.followed_at = 0;
    }
    emit_status(&app, &state);
    Ok(())
}

fn data_dir() -> std::path::PathBuf {
    if let Ok(d) = std::env::var("TSTREAMERFINDER_DATA") {
        return d.into();
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| ".".into())
        .join("data")
}

pub fn run() {
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    util::init_log(&dir);
    log("起動");
    let start_hidden = std::env::args().any(|a| a == "--hidden");

    tauri::Builder::default()
        // 2つ目の起動では、すでに動いている画面を前に出す。ただし --hidden 付き
        // (Windows の起動時の自動起動など)のときは、画面を出さない。
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !args.iter().any(|a| a == "--hidden") {
                show_main(app)
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .setup(move |app| {
            // 自動起動の登録があれば、今の exe の場所に合わせる(2つ目の起動ではここまで来ない)
            #[cfg(feature = "autostart")]
            autostart::sync_path();
            let db = db::Db::open(&dir.join("history.db")).map_err(|e| {
                log(&format!("履歴を開けません: {e}"));
                e
            })?;
            let state = Arc::new(AppState {
                data_dir: dir.clone(),
                tw: Arc::new(twitch::Twitch::new(&dir)),
                db,
                settings: Mutex::new(engine::load_settings(&dir)),
                inner: Mutex::new(engine::Inner::default()),
                wake: tokio::sync::Notify::new(),
                manual_scan: std::sync::atomic::AtomicBool::new(false),
            });
            app.manage(state.clone());
            // 残す期間を過ぎた履歴は、起動のたびに整理する
            engine::prune_history(&state, true);

            // 前回の結果が残っていれば、最初の取得を待たずに一覧を出す。
            // 以後はこのキャッシュ表示が通常経路になり、裏の取得が終わるたびに差し替わる。
            // 設定を読めなかったときは、期限で捨てない(履歴の整理と同じ扱い)
            let max_age = if settings::load_failed() {
                None
            } else {
                state.settings().retention_secs()
            };
            if let Some((streams, first_seen, saved_at)) = engine::load_last_streams(&dir, max_age)
            {
                let mut inner = state
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                inner.latest = streams;
                inner.first_seen = first_seen;
                inner.status.cache_at = saved_at;
            }

            let show_i = MenuItem::with_id(app, "show", "開く", true, None::<&str>)?;
            let scan_i = MenuItem::with_id(app, "scan", "今すぐ更新", true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "終了", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_i, &scan_i, &quit_i])?;
            let st_menu = state.clone();
            TrayIconBuilder::with_id("main")
                .icon(app.default_window_icon().cloned().ok_or("icon")?)
                .tooltip("配信者さがし")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, ev| match ev.id().as_ref() {
                    "show" => show_main(app),
                    "scan" => st_menu.request_scan(),
                    "quit" => {
                        if let Some(t) = app.try_state::<winstate::Tracker>() {
                            if let Some(w) = app.get_webview_window("main") {
                                t.update_webview(&w);
                            }
                            t.save();
                        }
                        log("終了");
                        app.exit(0)
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, ev| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = ev
                    {
                        show_main(tray.app_handle());
                    }
                })
                .build(app)?;

            // 窓の大きさと位置は、前に閉じたときのものに戻す(data/window.json)
            let tracker = winstate::Tracker::new(&dir);
            // 画面の保存データ(WebView2)も data フォルダの中に置く
            let win = tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::default())
                // 開発の確認用のビルド(識別子が .test)は、題名で見分けられるようにする
                .title(if app.config().identifier.ends_with(".test") {
                    "配信者さがし(テスト用)"
                } else {
                    "配信者さがし"
                })
                .inner_size(1280.0, 820.0)
                .min_inner_size(760.0, 500.0)
                .visible(false)
                .data_directory(dir.join("webview"))
                .build()?;
            tracker.restore(&win, start_hidden);
            if !start_hidden {
                let _ = win.show();
                tracker.apply_maximize(&win);
                let _ = win.set_focus();
            }
            app.manage(tracker);

            let h = app.handle().clone();
            let s1 = state.clone();
            tauri::async_runtime::spawn(engine::scan_loop(h.clone(), s1));
            tauri::async_runtime::spawn(engine::validate_loop(h, state));
            Ok(())
        })
        .on_window_event(|window, event| {
            let tracker = window.try_state::<winstate::Tracker>();
            match event {
                // ×で閉じてもトレイに残す
                WindowEvent::CloseRequested { api, .. } => {
                    if let Some(t) = &tracker {
                        t.update(window);
                        t.save();
                    }
                    let _ = window.hide();
                    api.prevent_close();
                }
                WindowEvent::Resized(_) | WindowEvent::Moved(_) => {
                    if let Some(t) = &tracker {
                        t.update(window);
                    }
                }
                // ほかの窓に切り替えたときにも書いておく(終了の操作を通らずに止まったときのため)
                WindowEvent::Focused(false) => {
                    if let Some(t) = &tracker {
                        t.update(window);
                        t.save();
                    }
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_status,
            get_settings,
            save_settings,
            scan_now,
            get_streams,
            set_mark,
            list_marked,
            exclude_game,
            search_categories,
            top_categories,
            set_browse,
            channel_history,
            open_channel,
            start_login,
            logout,
            test_notification,
            top_tags,
            storage_info,
            get_autostart,
            set_autostart,
            sound_slots,
            open_sounds_dir,
            about,
            ui_log
        ])
        .run(tauri::generate_context!())
        .unwrap_or_else(|e| log(&format!("起動に失敗しました: {e}")));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(id: &str, at: i64) -> Game {
        Game {
            id: id.into(),
            name: id.into(),
            added_at: at,
        }
    }

    #[test]
    fn stamp_excluded_keeps_old_time_and_stamps_new_ones() {
        let prev = vec![game("1", 100)];
        // 画面から届く値には日時が無い(0)ことがある
        let mut next = vec![game("1", 0), game("2", 0)];
        stamp_excluded(&prev, &mut next, 500);
        assert_eq!(next[0].added_at, 100);
        assert_eq!(next[1].added_at, 500);
    }

    #[test]
    fn release_build_has_no_autostart() {
        // 配布物(機能を入れないビルド)では None、手元の版では Some
        assert_eq!(get_autostart().is_some(), cfg!(feature = "autostart"));
    }
}
