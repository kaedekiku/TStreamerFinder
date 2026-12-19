#[cfg(feature = "autostart")]
mod autostart;
mod db;
mod engine;
mod raid;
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
    /// 利用者が残した一言のメモ(無ければ空)
    memo: String,
    /// 「似ている順」のときだけ: ♥ の配信者と何が似ているか
    similar: Option<String>,
}

#[derive(Serialize)]
struct StreamPage {
    total: usize,
    items: Vec<StreamItem>,
    /// 「似ている順」を選んだが ♥ の配信者がいないとき true(画面に案内を出す)
    no_liked: bool,
    /// 条件に合う配信のうち、♥ の配信者のもの(ページに分ける前の全体から。♥ 配信中の帯に使う)
    liked_live: Vec<LikedLive>,
    /// 一覧に出せる件数の上限(画面の「もっと見る」と作り直しの件数も、これに合わせる)
    max_shown: usize,
}

/// 一覧に出せる件数の上限。画面は作り直すときに、今出ている件数まで(この上限まで)取り直す。
const MAX_SHOWN: usize = 1000;

/// ランダム順の並びを決める値。配信者ごとに決まるので、取得の途中で配信が増えたり減ったりしても、
/// ほかの配信の前後は変わらない。種(seed)は取得 1 回ごとに変える。
fn shuffle_key(seed: u64, user_id: &str) -> u64 {
    // FNV-1a で ID を数にしてから、splitmix64 で混ぜる
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in user_id.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    let mut z = h ^ seed;
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[derive(Serialize)]
struct LikedLive {
    user_id: String,
    user_login: String,
    user_name: String,
    viewer_count: u32,
    game_name: String,
    started_at: String,
}

/// ♥ の配信者が次に配信しそうな時(記録が少ない人・決まった時間が無い人は含まない)
#[derive(Serialize)]
struct LikedNext {
    user_id: String,
    login: String,
    name: String,
    #[serde(flatten)]
    slot: db::NextSlot,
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
    // 設定のロックを握ったまま「日時を付ける → 保存 → 置き換え」までを行う。
    // 途中で手放すと、同時に来たカテゴリーの除外などの変更が、この保存で消えてしまう
    let (crawl_changed, turned_on, changed) = {
        let mut cur = state
            .settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        stamp_excluded(&cur.excluded_games, &mut s.excluded_games, now());
        settings::save(&state.settings_path(), &s)?;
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
    liked_only: Option<bool>,
) -> StreamPage {
    let s = state.settings();
    let marks = state.db.marks();
    // 「似ている順」の材料は、inner のロックを取る前に DB から読む
    let scorer = (sort == "similar" || sort == "foryou").then(|| {
        let followed_ids: Vec<String> = state
            .inner
            .lock()
            .map(|i| i.followed.iter().cloned().collect())
            .unwrap_or_default();
        similar::Scorer::new(&state.db.mark_profiles()).with_context(
            &s.followed_games
                .iter()
                .map(|g| g.id.clone())
                .collect::<Vec<_>>(),
            &s.followed_tags,
            &followed_ids,
        )
    });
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
    let mut inner = state
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // ランダム順の種。取得を始めるたびに変える(起動してまだ取得していないときは、ここで決める)
    if inner.shuffle_seed == 0 {
        inner.shuffle_seed = engine::new_shuffle_seed();
    }
    let seed = inner.shuffle_seed;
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
    let liked_live: Vec<LikedLive> = list
        .iter()
        .filter(|st| liked(&st.user_id))
        .map(|st| LikedLive {
            user_id: st.user_id.clone(),
            user_login: st.user_login.clone(),
            user_name: st.user_name.clone(),
            viewer_count: st.viewer_count,
            game_name: st.game_name.clone(),
            started_at: st.started_at.clone(),
        })
        .collect();
    // 「♥ 配信中」の帯を押したときは、♥ の配信者だけにする(ページに分ける前に絞る)
    if liked_only.unwrap_or(false) {
        list.retain(|st| liked(&st.user_id));
    }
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
        let mut scored: Vec<(f64, &twitch::HelixStream)> = list
            .into_iter()
            .map(|st| {
                (
                    if sort == "foryou" {
                        sc.score_recommended(st, fs(&st.user_id) > 0 && fs(&st.user_id) < day_ago)
                    } else {
                        sc.score(st)
                    },
                    st,
                )
            })
            .collect();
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
                // 前は呼ばれるたびに時刻を種にして混ぜ直していたので、作り直しや「もっと見る」のたびに
                // 並びが変わり、同じ配信が重なったり抜けたりした。種は取得 1 回ごとに固定する
                list.sort_by(|a, b| {
                    shuffle_key(seed, &a.user_id)
                        .cmp(&shuffle_key(seed, &b.user_id))
                        .then(a.user_login.cmp(&b.user_login))
                })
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
        .take(limit.min(MAX_SHOWN))
        .cloned()
        .collect();
    let ids: Vec<String> = page.iter().map(|s| s.user_id.clone()).collect();
    let followed = inner.followed.clone();
    let first_seen = inner.first_seen.clone();
    drop(inner);
    let stats = state.db.channel_stats(&ids);
    let slots = state.db.usual_slots(&ids);
    let memos = state.db.memos();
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
                // 画像のキャッシュキーは5分ごとに変える。Twitch のプレビューは数分ごとに
                // 更新され、配信開始直後は未生成で「404_preview」画像が返ることがある。
                // 配信ごとに固定すると、未生成のときの画像がキャッシュに残り続けてしまう。
                thumbnail: format!(
                    "{}?t={}",
                    st.thumbnail_url
                        .replace("{width}", "320")
                        .replace("{height}", "180"),
                    now() / 300
                ),
                liked: liked(&st.user_id),
                is_new: f > baseline && f > day_ago,
                followed: followed.contains(&st.user_id),
                fav_category: favcat(&st),
                seen_sessions: sessions,
                opened_count: opened,
                usual_slot: slots.get(&st.user_id).cloned(),
                memo: memos.get(&st.user_id).cloned().unwrap_or_default(),
                similar: scorer.as_ref().and_then(|sc| {
                    if sort == "foryou" {
                        sc.reason_recommended(&st, f > 0 && f < day_ago)
                    } else {
                        sc.reason(&st)
                    }
                }),
            }
        })
        .collect();
    StreamPage {
        total,
        items,
        no_liked,
        liked_live,
        max_shown: MAX_SHOWN,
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

/// メモの長さの上限(文字数)。一言のメモなので短くする
const MEMO_MAX_CHARS: usize = 100;

/// メモを整える。前後の空白を取り、改行は空白にし、長すぎる分は切る。
fn clean_memo(memo: &str) -> String {
    let one_line: String = memo
        .trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    one_line.trim().chars().take(MEMO_MAX_CHARS).collect()
}

/// Twitch のログイン名として正しいか(英数字と _ だけ、40 文字まで)
fn valid_login(login: &str) -> bool {
    !login.is_empty()
        && login.len() <= 40
        && login.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Twitch のユーザー ID として正しいか(数字だけ、20 桁まで)
fn valid_user_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
}

/// 表示名の長さの上限(文字数)
const NAME_MAX_CHARS: usize = 100;

/// 表示名を整える。制御文字は空白にし、前後の空白を取り、長すぎる分は切る。
fn clean_name(name: &str) -> String {
    let one_line: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    one_line.trim().chars().take(NAME_MAX_CHARS).collect()
}

#[tauri::command(async)]
fn set_memo(
    app: AppHandle,
    state: St,
    user_id: String,
    login: String,
    name: String,
    memo: String,
) -> Result<String, String> {
    if !valid_user_id(&user_id) {
        return Err("チャンネルの ID が正しくないため、メモを保存しませんでした".into());
    }
    if !valid_login(&login) {
        return Err("チャンネル名が正しくないため、メモを保存しませんでした".into());
    }
    let name = match clean_name(&name) {
        n if n.is_empty() => login.clone(),
        n => n,
    };
    let memo = clean_memo(&memo);
    state.db.set_memo(&user_id, &login, &name, &memo, now())?;
    let _ = app.emit("streams-updated", ());
    Ok(memo)
}

#[derive(Serialize)]
struct RaidCandidate {
    user_id: String,
    user_login: String,
    user_name: String,
    game_name: String,
    title: String,
    viewer_count: u32,
    started_at: String,
    liked: bool,
    followed: bool,
    reasons: Vec<String>,
    memo: String,
}

#[derive(Serialize)]
struct RaidList {
    /// 自分が配信中か(確かめられなかったときは null)
    self_live: Option<bool>,
    /// 自分の配信のカテゴリー(配信していなければ空)
    self_game: String,
    logged_in: bool,
    /// フォロー中の配信を読めなかったときの理由
    followed_error: Option<String>,
    min_viewers: u32,
    max_viewers: u32,
    items: Vec<RaidCandidate>,
}

/// レイド先の候補の上限
const RAID_MAX: usize = 50;

/// レイド先の候補。今の一覧(視聴者数の範囲内か ♥)と、Twitch でフォロー中の配信中のチャンネルから、
/// 日本語の配信を選び、規模の近い順(♥・フォロー中・同じカテゴリー・始めたばかりを少し前に)に並べる。
/// 非表示にしたチャンネルと自分は出さない。
#[tauri::command]
async fn raid_candidates(app: AppHandle, state: St<'_>) -> Result<RaidList, String> {
    let s = state.settings();
    let me = state.tw.user().await;
    let logged_in = me.is_some();
    let self_id = me.as_ref().map(|m| m.0.clone()).unwrap_or_default();
    // 自分の配信は、開いたときに確かめ直す(設定によっては取得のたびには確かめていないため)
    let (self_live, self_game_id, self_game) = if logged_in {
        match state.tw.own_stream().await {
            Ok(own) => {
                let live = own.is_some();
                state
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .status
                    .self_live = live;
                emit_status(&app, &state);
                let (gid, gname) = own.map(|o| (o.game_id, o.game_name)).unwrap_or_default();
                (Some(live), gid, gname)
            }
            Err(e) => {
                log(&format!("自分の配信中かを確かめられませんでした: {e}"));
                (None, String::new(), String::new())
            }
        }
    } else {
        (None, String::new(), String::new())
    };
    let (followed_live, followed_error) = if logged_in {
        match state.tw.followed_live().await {
            Ok(v) => (v, None),
            Err(e) => {
                log(&format!("フォロー中の配信を読めませんでした: {e}"));
                (Vec::new(), Some(e))
            }
        }
    } else {
        (Vec::new(), None)
    };
    let marks = state.db.marks();
    let memos = state.db.memos();
    let (latest, followed_set) = {
        let inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (inner.latest.clone(), inner.followed.clone())
    };
    let followed_ids: std::collections::HashSet<String> =
        followed_live.iter().map(|f| f.user_id.clone()).collect();
    let mut pool: std::collections::HashMap<String, twitch::HelixStream> =
        std::collections::HashMap::new();
    for st in latest.into_iter().chain(followed_live) {
        pool.entry(st.user_id.clone()).or_insert(st);
    }
    let now_t = now();
    let mut scored: Vec<(f64, RaidCandidate)> = pool
        .into_values()
        .filter(|st| st.language == "ja")
        .filter(|st| st.user_id != self_id)
        // 「/raid をコピー」でクリップボードに入れるので、ログイン名として正しいものだけにする
        .filter(|st| valid_login(&st.user_login))
        .filter(|st| marks.get(&st.user_id).copied().unwrap_or(0) >= 0)
        .map(|st| {
            let liked = marks.get(&st.user_id).copied().unwrap_or(0) > 0;
            let followed = followed_ids.contains(&st.user_id) || followed_set.contains(&st.user_id);
            let minutes_live = chrono::DateTime::parse_from_rfc3339(&st.started_at)
                .ok()
                .map(|t| (now_t - t.timestamp()) / 60);
            let r = raid::raid_score(
                &raid::RaidInput {
                    viewers: st.viewer_count,
                    liked,
                    followed,
                    same_category: !self_game_id.is_empty() && st.game_id == self_game_id,
                    minutes_live,
                },
                s.min_viewers,
                s.max_viewers,
            );
            (
                r.score,
                RaidCandidate {
                    memo: memos.get(&st.user_id).cloned().unwrap_or_default(),
                    user_id: st.user_id,
                    user_login: st.user_login,
                    user_name: st.user_name,
                    game_name: st.game_name,
                    title: st.title,
                    viewer_count: st.viewer_count,
                    started_at: st.started_at,
                    liked,
                    followed,
                    reasons: r.reasons,
                },
            )
        })
        .collect();
    scored.sort_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.1.user_login.cmp(&b.1.user_login))
    });
    Ok(RaidList {
        self_live,
        self_game,
        logged_in,
        followed_error,
        min_viewers: s.min_viewers,
        max_viewers: s.max_viewers,
        items: scored.into_iter().take(RAID_MAX).map(|(_, c)| c).collect(),
    })
}

/// ♥ の配信者ごとに、次に配信しそうな曜日・時刻(近い順)。
/// 前は画面が ♥ の人数分だけ履歴を読んでいたので、1 回でまとめて返す。
#[tauri::command(async)]
fn liked_next(state: St) -> Vec<LikedNext> {
    let starts = state.db.liked_starts();
    let now_local = chrono::Local::now();
    let mut out: Vec<LikedNext> = state
        .db
        .list_marked(1)
        .into_iter()
        .filter_map(|c| {
            let slot = db::next_slot(starts.get(&c.user_id)?, now_local)?;
            Some(LikedNext {
                user_id: c.user_id,
                login: c.login,
                name: c.name,
                slot,
            })
        })
        .collect();
    out.sort_by(|a, b| a.slot.at.cmp(&b.slot.at).then(a.name.cmp(&b.name)));
    out
}

#[tauri::command(async)]
fn list_marked(state: St, mark: i32) -> Vec<db::ChannelRow> {
    state.db.list_marked(mark)
}

#[tauri::command(async)]
fn exclude_game(app: AppHandle, state: St, id: String, name: String) -> Result<Settings, String> {
    // save_settings と同じく、ロックを握ったまま読み・保存・置き換えまでを行う
    let s = {
        let mut cur = state
            .settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut s = cur.clone();
        if !s.excluded_games.iter().any(|g| g.id == id) {
            s.excluded_games.push(Game {
                id,
                name,
                added_at: now(),
            });
        }
        let s = s.normalize();
        settings::save(&state.settings_path(), &s)?;
        *cur = s.clone();
        s
    };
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

// ---------------- ビデオ・チャンネル検索 ----------------

#[derive(Serialize)]
struct VideoItem {
    id: String,
    user_id: String,
    user_login: String,
    user_name: String,
    title: String,
    published_at: String,
    url: String,
    thumbnail: String,
    /// カテゴリ(「カテゴリーを除外」ボタン用)。カテゴリで探したときはそのカテゴリ、
    /// チャンネルで探したときはそのチャンネルの現在のカテゴリ
    /// (Twitch の videos にはビデオ自体のカテゴリが含まれないため)。
    game_id: String,
    game_name: String,
    view_count: i64,
    language: String,
    video_type: String,
    duration: String,
}

#[derive(Serialize)]
struct VideoPage {
    /// 何で探したか(カテゴリ名やチャンネル名)。画面の見出しに出す。
    source_label: String,
    /// 探し方の説明(画面の見出しの横に出す)。無ければ空。
    note: String,
    /// 解決済みのカテゴリ ID / チャンネル ID(続きを取るときに使う)
    resolved_id: String,
    items: Vec<VideoItem>,
    cursor: Option<String>,
}

fn str_field(v: &serde_json::Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn tags_field(v: &serde_json::Value) -> Vec<String> {
    v.get("tags")
        .and_then(|t| t.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|t| t.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// ビデオ(アーカイブ・ハイライト・アップロード)を探す。
/// mode="category" はカテゴリ名、mode="channel" はチャンネル名で探す
/// (Twitch の videos は user_id か game_id が必須で、キーワード検索は無いため)。
/// after に前回の cursor を渡すと続きを取る(そのとき query は解決済みの ID として扱う)。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn search_videos(
    state: St<'_>,
    mode: String,
    query: String,
    language: Option<String>,
    video_type: Option<String>,
    period: Option<String>,
    sort: Option<String>,
    after: Option<String>,
    resolved_id: Option<String>,
    source_label: Option<String>,
) -> Result<VideoPage, String> {
    let pick = |v: Option<String>, allowed: &[&str], default: &str| -> String {
        match v {
            Some(s) if allowed.contains(&s.as_str()) => s,
            _ => default.to_string(),
        }
    };
    let video_type = pick(
        video_type,
        &["all", "archive", "highlight", "upload"],
        "all",
    );
    let period = pick(period, &["all", "day", "week", "month"], "all");
    let sort = pick(sort, &["time", "trending", "views"], "time");
    let language = language.map(|l| l.trim().to_lowercase()).filter(|l| {
        (2..=5).contains(&l.len()) && l.chars().all(|c| c.is_ascii_lowercase() || c == '-')
    });

    // キーワードをカテゴリ ID / チャンネル ID に解決する(続き取得のときは解決済みを使う)
    // game はカテゴリで探したときの (ID, 名前)。カードの「カテゴリーを除外」に使う。
    let mut game: Option<(String, String)> = None;
    let (id_param, id_value, label) = match (resolved_id, source_label) {
        (Some(id), Some(label)) if !id.is_empty() => {
            if mode != "channel" {
                // 見出し「カテゴリ「名前」のビデオ」から名前を取り出す(無ければ入力した言葉)
                let name = label
                    .split('「')
                    .nth(1)
                    .and_then(|s| s.split('」').next())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| query.trim())
                    .to_string();
                game = Some((id.clone(), name));
            }
            (
                if mode == "channel" {
                    "user_id"
                } else {
                    "game_id"
                },
                id,
                label,
            )
        }
        _ => {
            let q = query.trim();
            if q.is_empty() {
                return Err("探す言葉を入力してください".into());
            }
            if mode == "channel" {
                let data = state.tw.search_channels(q, 20).await?;
                let arr = data.as_array().cloned().unwrap_or_default();
                let hit = arr
                    .iter()
                    .find(|c| {
                        str_field(c, "broadcaster_login").eq_ignore_ascii_case(q)
                            || str_field(c, "display_name").eq_ignore_ascii_case(q)
                    })
                    .or_else(|| arr.first())
                    .ok_or_else(|| format!("チャンネル「{q}」が見つかりませんでした"))?;
                (
                    "user_id",
                    str_field(hit, "id"),
                    format!("{} のビデオ", str_field(hit, "display_name")),
                )
            } else {
                let data = state.tw.search_categories(q).await?;
                let arr = data.as_array().cloned().unwrap_or_default();
                let hit = arr
                    .iter()
                    .find(|c| str_field(c, "name").eq_ignore_ascii_case(q))
                    .or_else(|| arr.first())
                    .ok_or_else(|| format!("カテゴリ「{q}」が見つかりませんでした"))?;
                game = Some((str_field(hit, "id"), str_field(hit, "name")));
                (
                    "game_id",
                    str_field(hit, "id"),
                    format!("カテゴリ「{}」のビデオ", str_field(hit, "name")),
                )
            }
        }
    };
    if id_value.is_empty() {
        return Err("探す対象を特定できませんでした".into());
    }

    let resolved_id = id_value.clone();
    let mut q: Vec<(&str, String)> = vec![
        (id_param, id_value),
        ("first", "50".to_string()),
        ("type", video_type),
        ("period", period),
        ("sort", sort),
    ];
    if let Some(l) = language {
        q.push(("language", l));
    }
    if let Some(a) = after.filter(|a| !a.is_empty()) {
        q.push(("after", a));
    }
    let v = state.tw.videos(&q).await?;
    let raw: Vec<serde_json::Value> = v["data"].as_array().cloned().unwrap_or_default();
    // チャンネルで探したときは、各チャンネルの現在のカテゴリを引く(除外ボタン用)。
    // 引けなくても検索自体は続ける。
    let chan_game: std::collections::HashMap<String, (String, String)> = if game.is_none() {
        let mut ids: Vec<String> = raw.iter().map(|d| str_field(d, "user_id")).collect();
        ids.sort();
        ids.dedup();
        state
            .tw
            .channels_by_ids(&ids)
            .await
            .map(|infos| {
                infos
                    .iter()
                    .map(|c| {
                        (
                            str_field(c, "broadcaster_id"),
                            (str_field(c, "game_id"), str_field(c, "game_name")),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        std::collections::HashMap::new()
    };
    // 非表示にしたチャンネル・除外したカテゴリーのビデオは出さない(ライブ一覧と同じ扱い)
    let marks = state.db.marks();
    let excluded: std::collections::HashSet<String> = state
        .settings()
        .excluded_games
        .iter()
        .map(|g| g.id.clone())
        .collect();
    let items: Vec<VideoItem> = Some(&raw)
        .map(|arr| {
            arr.iter()
                .filter(|d| marks.get(&str_field(d, "user_id")).copied().unwrap_or(0) >= 0)
                .map(|d| {
                    let id = str_field(d, "id");
                    VideoItem {
                        url: if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
                            format!("https://www.twitch.tv/videos/{id}")
                        } else {
                            String::new()
                        },
                        thumbnail: str_field(d, "thumbnail_url")
                            .replace("%{width}x%{height}", "640x360"),
                        game_id: game
                            .as_ref()
                            .map(|g| g.0.clone())
                            .or_else(|| {
                                chan_game.get(&str_field(d, "user_id")).map(|g| g.0.clone())
                            })
                            .unwrap_or_default(),
                        game_name: game
                            .as_ref()
                            .map(|g| g.1.clone())
                            .or_else(|| {
                                chan_game.get(&str_field(d, "user_id")).map(|g| g.1.clone())
                            })
                            .unwrap_or_default(),
                        view_count: d.get("view_count").and_then(|x| x.as_i64()).unwrap_or(0),
                        id,
                        user_id: str_field(d, "user_id"),
                        user_login: str_field(d, "user_login"),
                        user_name: str_field(d, "user_name"),
                        title: str_field(d, "title"),
                        published_at: str_field(d, "published_at"),
                        language: str_field(d, "language"),
                        video_type: str_field(d, "type"),
                        duration: str_field(d, "duration"),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let items: Vec<VideoItem> = items
        .into_iter()
        .filter(|it| it.game_id.is_empty() || !excluded.contains(&it.game_id))
        .collect();
    Ok(VideoPage {
        source_label: label,
        note: String::new(),
        resolved_id,
        items,
        cursor: v["pagination"]["cursor"]
            .as_str()
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty()),
    })
}

#[tauri::command]
async fn search_clips(
    state: St<'_>,
    mode: String,
    query: String,
    period: Option<String>,
    after: Option<String>,
    resolved_id: Option<String>,
) -> Result<serde_json::Value, String> {
    if mode == "favorite_all" {
        let mut items = Vec::new();
        for game in query.split(',').filter(|x| !x.is_empty()).take(100) {
            let mut p = vec![("game_id", game.to_string()), ("first", "20".to_string())];
            match period.as_deref().unwrap_or("all") {
                "day" => p.push((
                    "started_at",
                    (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339(),
                )),
                "week" => p.push((
                    "started_at",
                    (chrono::Utc::now() - chrono::Duration::days(7)).to_rfc3339(),
                )),
                "month" => p.push((
                    "started_at",
                    (chrono::Utc::now() - chrono::Duration::days(30)).to_rfc3339(),
                )),
                _ => {}
            }
            let result = state.tw.get("clips", &p).await?;
            if let Some(a) = result["data"].as_array() {
                items.extend(a.clone());
            }
        }
        return Ok(serde_json::json!({"data":items,"pagination":{}}));
    }
    let mut id = resolved_id.unwrap_or_default();
    let mut param = "game_id";
    let q = query.trim();
    if mode == "channel" {
        param = "broadcaster_id";
    }
    if id.is_empty() {
        if q.is_empty() {
            return Err("カテゴリかチャンネル名を入力してください".into());
        }
        if mode == "channel" {
            // search_channels は data の配列をそのまま返す(前は ["data"] をもう一度引いていて、必ず空になっていた)
            let found = state.tw.search_channels(q, 20).await?;
            let arr = found.as_array().cloned().unwrap_or_default();
            id = arr
                .iter()
                .find(|x| {
                    str_field(x, "broadcaster_login").eq_ignore_ascii_case(q)
                        || str_field(x, "display_name").eq_ignore_ascii_case(q)
                })
                .or_else(|| arr.first())
                .map(|x| str_field(x, "id"))
                .unwrap_or_default();
        } else {
            let found = state.tw.search_categories(q).await?;
            let arr = found.as_array().cloned().unwrap_or_default();
            id = arr
                .iter()
                .find(|x| str_field(x, "name").eq_ignore_ascii_case(q))
                .or_else(|| arr.first())
                .map(|x| str_field(x, "id"))
                .unwrap_or_default();
        }
    }
    if id.is_empty() {
        return Err("検索対象が見つかりませんでした".into());
    }
    let mut args = vec![(param, id), ("first", "50".into())];
    match period.as_deref().unwrap_or("all") {
        "day" => args.push((
            "started_at",
            (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339(),
        )),
        "week" => args.push((
            "started_at",
            (chrono::Utc::now() - chrono::Duration::days(7)).to_rfc3339(),
        )),
        "month" => args.push((
            "started_at",
            (chrono::Utc::now() - chrono::Duration::days(30)).to_rfc3339(),
        )),
        _ => {}
    }
    if let Some(c) = after.filter(|x| !x.is_empty()) {
        args.push(("after", c));
    }
    state.tw.get("clips", &args).await
}

/// フォロー中のチャンネル ID の集合と、それが分かるかどうか。
/// ログインして使っていて、まだ一度も取っていないときは、ここで読み取りだけ行う
/// (user:read:follows。フォロー/解除の API は Twitch が2021年に廃止したため無い)。
async fn followed_set(state: &AppState) -> (std::collections::HashSet<String>, bool) {
    if state.tw.no_login() || state.tw.user().await.is_none() {
        return (std::collections::HashSet::new(), false);
    }
    let (set, at) = {
        let inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (inner.followed.clone(), inner.followed_at)
    };
    if at > 0 {
        return (set, true);
    }
    match state.tw.followed_ids().await {
        Ok(f) => {
            let mut inner = state
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.followed = f.clone();
            inner.followed_at = now();
            (f, true)
        }
        Err(e) => {
            log(&format!("フォロー中のチャンネルを取れませんでした: {e}"));
            (set, false)
        }
    }
}

/// フォロー中のチャンネル一覧を取り直す(Twitch のページでフォロー/解除したあと用)。
#[tauri::command]
async fn refresh_followed(app: AppHandle, state: St<'_>) -> Result<usize, String> {
    if state.tw.no_login() {
        return Err("ログインなしで使っているあいだは、フォロー中のチャンネルを取れません".into());
    }
    if state.tw.user().await.is_none() {
        return Err("ログインしていません".into());
    }
    let f = state.tw.followed_ids().await?;
    let n = f.len();
    {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.followed = f;
        inner.followed_at = now();
    }
    emit_status(&app, &state);
    let _ = app.emit("streams-updated", ());
    Ok(n)
}

/// 好きなカテゴリ(フォロー中のカテゴリ)すべてのビデオをまとめて探す。
/// Twitch の videos は game_id が1つしか指定できないため、カテゴリごとに取って混ぜる。
/// after にはカテゴリごとの続き位置を JSON で入れて渡す(画面は中身を見ない)。
#[tauri::command]
async fn search_videos_favorite_all(
    state: St<'_>,
    language: Option<String>,
    video_type: Option<String>,
    period: Option<String>,
    sort: Option<String>,
    after: Option<String>,
) -> Result<VideoPage, String> {
    let pick = |v: Option<String>, allowed: &[&str], default: &str| -> String {
        match v {
            Some(s) if allowed.contains(&s.as_str()) => s,
            _ => default.to_string(),
        }
    };
    let video_type = pick(
        video_type,
        &["all", "archive", "highlight", "upload"],
        "all",
    );
    let period = pick(period, &["all", "day", "week", "month"], "all");
    let sort = pick(sort, &["time", "trending", "views"], "time");
    let language = language.map(|l| l.trim().to_lowercase()).filter(|l| {
        (2..=5).contains(&l.len()) && l.chars().all(|c| c.is_ascii_lowercase() || c == '-')
    });
    let games = state.settings().followed_games;
    if games.is_empty() {
        return Err(
            "好きなカテゴリーがまだありません。カテゴリー検索で「☆ フォロー」を押すと入ります"
                .into(),
        );
    }
    // 続き位置(カテゴリ ID → cursor)。after が無いときは全部最初から。
    let cursors: std::collections::HashMap<String, String> = after
        .as_deref()
        .and_then(|a| serde_json::from_str(a).ok())
        .unwrap_or_default();
    let first_page = after.is_none();
    // 1カテゴリあたりの件数。全部で最大240件くらいに収める。
    let per_game = (240 / games.len()).clamp(10, 50);
    let marks = state.db.marks();
    let excluded: std::collections::HashSet<String> = state
        .settings()
        .excluded_games
        .iter()
        .map(|g| g.id.clone())
        .collect();
    // (カテゴリ内での順位, ビデオ)。「話題の順」はカテゴリをまたいだ点数が無いため、
    // 各カテゴリの順位をそろえて混ぜる(1位同士、2位同士…の順)。
    let mut ranked: Vec<(usize, VideoItem)> = Vec::new();
    let mut next_cursors: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut fetched_games = 0usize;
    for g in &games {
        if excluded.contains(&g.id) {
            continue;
        }
        let after_g = if first_page {
            None
        } else {
            match cursors.get(&g.id) {
                Some(c) if !c.is_empty() => Some(c.clone()),
                _ => continue, // このカテゴリはもう続きが無い
            }
        };
        let mut q: Vec<(&str, String)> = vec![
            ("game_id", g.id.clone()),
            ("first", per_game.to_string()),
            ("type", video_type.clone()),
            ("period", period.clone()),
            ("sort", sort.clone()),
        ];
        if let Some(l) = &language {
            q.push(("language", l.clone()));
        }
        if let Some(a) = after_g {
            q.push(("after", a));
        }
        let v = state.tw.videos(&q).await?;
        fetched_games += 1;
        if let Some(c) = v["pagination"]["cursor"].as_str().filter(|c| !c.is_empty()) {
            next_cursors.insert(g.id.clone(), c.to_string());
        }
        let raw: Vec<serde_json::Value> = v["data"].as_array().cloned().unwrap_or_default();
        for (rank, d) in raw.iter().enumerate() {
            let id = str_field(d, "id");
            if id.is_empty() || !seen.insert(id.clone()) {
                continue;
            }
            if marks.get(&str_field(d, "user_id")).copied().unwrap_or(0) < 0 {
                continue;
            }
            ranked.push((
                rank,
                VideoItem {
                    url: if id.chars().all(|c| c.is_ascii_digit()) {
                        format!("https://www.twitch.tv/videos/{id}")
                    } else {
                        String::new()
                    },
                    thumbnail: str_field(d, "thumbnail_url")
                        .replace("%{width}x%{height}", "640x360"),
                    game_id: g.id.clone(),
                    game_name: g.name.clone(),
                    view_count: d.get("view_count").and_then(|x| x.as_i64()).unwrap_or(0),
                    id,
                    user_id: str_field(d, "user_id"),
                    user_login: str_field(d, "user_login"),
                    user_name: str_field(d, "user_name"),
                    title: str_field(d, "title"),
                    published_at: str_field(d, "published_at"),
                    language: str_field(d, "language"),
                    video_type: str_field(d, "type"),
                    duration: str_field(d, "duration"),
                },
            ));
        }
    }
    match sort.as_str() {
        "views" => ranked.sort_by(|a, b| {
            b.1.view_count
                .cmp(&a.1.view_count)
                .then(b.1.published_at.cmp(&a.1.published_at))
        }),
        "trending" => {
            ranked.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.view_count.cmp(&a.1.view_count)))
        }
        _ => ranked.sort_by(|a, b| b.1.published_at.cmp(&a.1.published_at)),
    }
    let items: Vec<VideoItem> = ranked.into_iter().map(|(_, it)| it).collect();
    Ok(VideoPage {
        source_label: format!("好きなカテゴリすべて({}件)のビデオ", games.len()),
        note: format!(
            "{fetched_games}カテゴリから最大{per_game}件ずつ取って混ぜています。「もっと見る」で各カテゴリの続きを取ります。"
        ),
        resolved_id: "__favorite_all__".into(),
        items,
        cursor: if next_cursors.is_empty() {
            None
        } else {
            serde_json::to_string(&next_cursors).ok()
        },
    })
}

#[derive(Serialize)]
struct ChannelItem {
    user_id: String,
    login: String,
    name: String,
    language: String,
    game_name: String,
    title: String,
    tags: Vec<String>,
    is_live: bool,
    thumbnail: String,
    /// Twitch でフォロー中か(ログインして使っているときだけ分かる)。
    /// Twitch の公式 API ではフォロー/解除ができない(2021年に廃止)ため、
    /// カードのボタンは Twitch のチャンネルページを開く形にしている。
    followed: bool,
    /// フォロー状態が分かるか(false のときは followed を信用しない)。
    /// ログインなし(アプリ用トークン)や未ログインでは分からない。
    followed_known: bool,
    /// このアプリで ♥ を付けているか
    liked: bool,
    /// 履歴で最後に見かけた時刻(名前で探したときは 0 = 不明)
    last_seen: i64,
    sessions: i64,
}

#[derive(Serialize)]
struct ChannelPage {
    items: Vec<ChannelItem>,
    /// 探し方と限界の説明。画面に出す。
    note: String,
}

/// チャンネルを探す。配信していないチャンネルも対象。
/// - 名前(query)があるとき: Twitch の検索(前方一致、オフライン含む)で探し、タグ・言語で絞る。
/// - 名前が無くタグだけのとき: Twitch にはタグで引く API が無いため、
///   履歴(history.db)の「直近の配信のタグ」で候補を出し、今のタグ設定と配信中かどうかを
///   API で確かめてから出す。履歴に無いチャンネルは出てこない。
#[tauri::command]
async fn search_channels_offline(
    state: St<'_>,
    query: String,
    tag: String,
    language: Option<String>,
) -> Result<ChannelPage, String> {
    let query = query.trim().to_string();
    let tag = tag.trim().to_string();
    let language = language
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty());
    let tag_ok =
        |tags: &[String]| tag.is_empty() || tags.iter().any(|t| t.eq_ignore_ascii_case(&tag));
    let lang_ok = |lang: &str| language.as_deref().is_none_or(|l| l == lang);
    // フォロー中かどうかと ♥(カードの表示用)
    let (followed, followed_known) = followed_set(&state).await;
    let marks = state.db.marks();
    let liked = |id: &str| marks.get(id).copied().unwrap_or(0) > 0;

    if !query.is_empty() {
        let data = state.tw.search_channels(&query, 50).await?;
        let items = data
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|c| {
                        let tags = tags_field(c);
                        let lang = str_field(c, "broadcaster_language");
                        if !tag_ok(&tags) || !lang_ok(&lang) {
                            return None;
                        }
                        Some(ChannelItem {
                            user_id: str_field(c, "id"),
                            login: str_field(c, "broadcaster_login"),
                            name: str_field(c, "display_name"),
                            language: lang,
                            game_name: str_field(c, "game_name"),
                            title: str_field(c, "title"),
                            tags,
                            is_live: c.get("is_live").and_then(|x| x.as_bool()).unwrap_or(false),
                            thumbnail: str_field(c, "thumbnail_url"),
                            followed: followed.contains(&str_field(c, "id")),
                            followed_known,
                            liked: liked(&str_field(c, "id")),
                            last_seen: 0,
                            sessions: 0,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        return Ok(ChannelPage {
            items,
            note: "名前の前方一致で探しています(配信していないチャンネルも含みます)。".into(),
        });
    }

    if tag.is_empty() {
        return Err("名前かタグのどちらかを入力してください".into());
    }
    // 履歴から候補を出し、今の状態を API で確かめる
    let candidates = state.db.channels_by_tag(&tag, None, 200);
    if candidates.is_empty() {
        return Ok(ChannelPage {
            items: Vec::new(),
            note: format!(
                "履歴の中で、直近の配信にタグ「{tag}」が付いていたチャンネルはありませんでした。タグだけの検索は履歴にあるチャンネルが対象です。"
            ),
        });
    }
    let ids: Vec<String> = candidates.iter().map(|c| c.user_id.clone()).collect();
    let infos = state.tw.channels_by_ids(&ids).await?;
    let live = state.tw.streams_by_ids(&ids).await?;
    let users = state.tw.users_by_ids(&ids).await?;
    let info_of = |id: &str| infos.iter().find(|c| str_field(c, "broadcaster_id") == id);
    let live_ids: std::collections::HashSet<String> =
        live.iter().map(|s| str_field(s, "user_id")).collect();
    let thumb_of = |id: &str| {
        users
            .iter()
            .find(|u| str_field(u, "id") == id)
            .map(|u| str_field(u, "profile_image_url"))
            .unwrap_or_default()
    };
    let mut items: Vec<ChannelItem> = candidates
        .iter()
        .filter_map(|c| {
            let info = info_of(&c.user_id);
            // 今のタグ設定で確かめる。取れなかったときだけ、履歴のタグで判断する
            let (tags, lang, game_name, title) = match info {
                Some(i) => (
                    tags_field(i),
                    str_field(i, "broadcaster_language"),
                    str_field(i, "game_name"),
                    str_field(i, "title"),
                ),
                None => (
                    c.last_tags.clone(),
                    String::new(),
                    c.last_game.clone(),
                    String::new(),
                ),
            };
            if !tag_ok(&tags) || !lang_ok(&lang) {
                return None;
            }
            Some(ChannelItem {
                user_id: c.user_id.clone(),
                login: c.login.clone(),
                name: c.name.clone(),
                language: lang,
                game_name,
                title,
                tags,
                is_live: live_ids.contains(&c.user_id),
                thumbnail: thumb_of(&c.user_id),
                followed: followed.contains(&c.user_id),
                followed_known,
                liked: liked(&c.user_id),
                last_seen: c.last_seen,
                sessions: c.sessions,
            })
        })
        .collect();
    // 配信中を先に、そのあとは最近見かけた順(候補の並びはそのまま)
    items.sort_by_key(|c| !c.is_live);
    items.truncate(100);
    Ok(ChannelPage {
        items,
        note: format!(
            "履歴で直近の配信にタグ「{tag}」が付いていたチャンネルから、今もそのタグを設定しているものを出しています。履歴に無いチャンネルは出てきません。"
        ),
    })
}

/// 検証済みの Twitch URL を、選ばれたブラウザで開く。
/// 指定ブラウザはシェルを経由せず、実行ファイルへ URL を1つの引数として渡す。
fn open_url_with_browser_choice(
    app: &AppHandle,
    state: &St,
    url: String,
    browser_choice: Option<String>,
) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    match browser_choice.as_deref() {
        None | Some("default") => app
            .opener()
            .open_url(url, None::<&str>)
            .map_err(|e| e.to_string()),
        Some("custom") => {
            let path = state.settings().browser_path;
            let path = path.trim();
            if path.is_empty() {
                return Err("指定ブラウザが設定されていません。設定の「ブラウザ」で実行ファイルのパスを入れてください".into());
            }
            let exe = std::path::Path::new(path);
            let is_exe = exe
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.eq_ignore_ascii_case("exe"));
            if !is_exe || !exe.is_file() {
                return Err(format!(
                    "指定ブラウザの実行ファイルが見つかりません: {path}"
                ));
            }
            std::process::Command::new(exe)
                .arg(url)
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("指定ブラウザを起動できませんでした: {e}"))
        }
        Some(_) => Err("ブラウザの選び方が正しくありません".into()),
    }
}

/// ビデオを Twitch で開く。ID は数字だけを受け付ける。
#[tauri::command(async)]
fn open_video(
    app: AppHandle,
    state: St,
    video_id: String,
    browser_choice: Option<String>,
) -> Result<(), String> {
    if video_id.is_empty() || video_id.len() > 20 || !video_id.chars().all(|c| c.is_ascii_digit()) {
        return Err("ビデオの ID が正しくありません".into());
    }
    open_url_with_browser_choice(
        &app,
        &state,
        format!("https://www.twitch.tv/videos/{video_id}"),
        browser_choice,
    )
}

#[tauri::command(async)]
fn open_clip(
    app: AppHandle,
    state: St,
    url: String,
    browser_choice: Option<String>,
) -> Result<(), String> {
    let prefix = "https://clips.twitch.tv/";
    let slug = url
        .strip_prefix(prefix)
        .or_else(|| {
            url.strip_prefix("https://www.twitch.tv/")
                .and_then(|x| x.split_once("/clip/").map(|(_, s)| s))
        })
        .unwrap_or("");
    if slug.is_empty()
        || slug.len() > 100
        || !slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("クリップの URL が正しくありません".into());
    }
    open_url_with_browser_choice(&app, &state, url, browser_choice)
}

#[tauri::command(async)]
fn open_channel(
    app: AppHandle,
    state: St,
    user_id: String,
    login: String,
    browser_choice: Option<String>,
) -> Result<(), String> {
    if !valid_login(&login) {
        return Err("チャンネル名が正しくありません".into());
    }
    open_url_with_browser_choice(
        &app,
        &state,
        format!("https://www.twitch.tv/{login}"),
        browser_choice,
    )?;
    // キャンセルや起動失敗では「開いた」ことにしない
    state.db.note_opened(&user_id);
    Ok(())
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

/// ループを見張る。中でパニックしたら記録し、30 秒待ってから起動し直す
/// (トレイには残っているのに、取得だけが止まったままにならないように)。
fn spawn_supervised<F, Fut>(name: &'static str, state: Arc<AppState>, make: F)
where
    F: Fn() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    tauri::async_runtime::spawn(async move {
        loop {
            match tauri::async_runtime::spawn(make()).await {
                Ok(()) => break,
                Err(e) => {
                    log(&format!(
                        "{name}が止まったので、30 秒後に起動し直します: {e}"
                    ));
                    // 取得の途中で止まると「取得中」の印が残り、以後の取得を断ってしまうので外す
                    state
                        .inner
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .status
                        .scanning = false;
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    });
}

/// 画面(WebView2)のディスクキャッシュの上限。320x180 のサムネイルなら 2,000 枚ほど入る。
const WEBVIEW_DISK_CACHE_BYTES: u64 = 50 * 1024 * 1024;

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
    // パニックしたら app.log に残す(窓だけのアプリなので、ほかには何も残らない)
    std::panic::set_hook(Box::new(|info| {
        log(&format!("内部のエラーで処理が止まりました: {info}"));
    }));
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
            // 「起動」はここで書く。2つ目の起動(すでに動いているとき)はここまで来ないので、
            // 起動と終了の数が合う。
            log(&format!("起動 {}", env!("CARGO_PKG_VERSION")));
            #[cfg(feature = "autostart")]
            autostart::sync_path();
            let db = db::Db::open(&dir.join("history.db")).map_err(|e| {
                log(&format!("履歴を開けません: {e}"));
                e
            })?;
            // トレイの「終了」を通らずに止まったかを、次の起動で分かるようにする
            if db.meta_get("running").as_deref() == Some("1") {
                log("前回は「終了」を通らずに止まりました(Windows の終了・強制終了・異常終了のどれかです)");
            }
            db.meta_set("running", "1");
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
                        st_menu.db.meta_set("running", "0");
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
                // 画像のキャッシュに上限を付ける。ライブのサムネイルは URL を 5 分ごとに変えるので、
                // 上限が無いと古い画像が数百 MB たまる(実測で 420MB)。
                // この指定は Tauri の既定の引数を置き換えるので、既定の --disable-features も書く。
                .additional_browser_args(&format!(
                    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --disk-cache-size={}",
                    WEBVIEW_DISK_CACHE_BYTES
                ))
                .build()?;
            tracker.restore(&win, start_hidden);
            if !start_hidden {
                let _ = win.show();
                tracker.apply_maximize(&win);
                let _ = win.set_focus();
            }
            app.manage(tracker);

            let h = app.handle().clone();
            let (h1, s1) = (h.clone(), state.clone());
            spawn_supervised("取得のループ", state.clone(), move || {
                engine::scan_loop(h1.clone(), s1.clone())
            });
            let (h2, s2) = (h, state.clone());
            spawn_supervised("ログインの確認のループ", state, move || {
                engine::validate_loop(h2.clone(), s2.clone())
            });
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
            set_memo,
            liked_next,
            raid_candidates,
            list_marked,
            exclude_game,
            search_categories,
            top_categories,
            search_videos,
            search_clips,
            search_videos_favorite_all,
            search_channels_offline,
            refresh_followed,
            open_video,
            open_clip,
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

    #[test]
    fn memo_is_one_trimmed_line_within_the_limit() {
        assert_eq!(
            clean_memo("  歌がうまい\n夜に強い  "),
            "歌がうまい 夜に強い"
        );
        assert_eq!(clean_memo("   "), "");
        let long = "あ".repeat(MEMO_MAX_CHARS + 20);
        assert_eq!(clean_memo(&long).chars().count(), MEMO_MAX_CHARS);
    }

    #[test]
    fn login_and_user_id_are_checked_before_use() {
        assert!(valid_login("some_streamer_01"));
        assert!(valid_login(&"a".repeat(40)));
        assert!(!valid_login(""));
        assert!(!valid_login(&"a".repeat(41)));
        assert!(!valid_login("a b"));
        assert!(!valid_login("abc\n/ban x"));
        assert!(!valid_login("../x"));
        assert!(!valid_login("あいう"));
        assert!(valid_user_id("123456789"));
        assert!(!valid_user_id(""));
        assert!(!valid_user_id("12a"));
        assert!(!valid_user_id("-1"));
        assert!(!valid_user_id(&"1".repeat(21)));
    }

    #[test]
    fn name_has_no_control_chars_and_is_cut() {
        assert_eq!(clean_name(" 配信\n者\t名 "), "配信 者 名");
        assert_eq!(clean_name("\u{7}\u{1b}"), "");
        let long = "名".repeat(NAME_MAX_CHARS + 5);
        assert_eq!(clean_name(&long).chars().count(), NAME_MAX_CHARS);
    }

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

    #[test]
    fn random_order_is_fixed_per_seed_and_survives_list_changes() {
        fn order<'a>(seed: u64, ids: &[&'a str]) -> Vec<&'a str> {
            let mut v: Vec<&'a str> = ids.to_vec();
            v.sort_by_key(|id| shuffle_key(seed, id));
            v
        }
        let ids: Vec<String> = (0..50).map(|i| format!("{}", 1000 + i)).collect();
        let all: Vec<&str> = ids.iter().map(|s| s.as_str()).collect();
        let a = order(7, &all);
        // 同じ種なら、何度並べても同じ(作り直しや「もっと見る」で並びが変わらない)
        assert_eq!(a, order(7, &all));
        // 取得の途中で配信が減っても、残った配信の前後は変わらない
        let fewer: Vec<&str> = all
            .iter()
            .copied()
            .filter(|id| !id.ends_with('3'))
            .collect();
        let kept: Vec<&str> = a.iter().copied().filter(|id| !id.ends_with('3')).collect();
        assert_eq!(order(7, &fewer), kept);
        // 種が変われば(次の取得)、並びも変わる
        assert_ne!(a, order(8, &all));
        // 元の順(ID の順)のままではない
        assert_ne!(a, all);
    }
}
