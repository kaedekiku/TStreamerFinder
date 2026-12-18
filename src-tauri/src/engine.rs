//! 定期的な取得、絞り込み、通知。絞り込みは matches() の1か所にまとめ、一覧と通知の両方で使う。

use crate::db::Db;
use crate::settings::{self, Settings};
use crate::twitch::{HelixStream, Twitch, NOT_LOGGED_IN};
use crate::util::{log, now};
use chrono::Timelike;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter};

#[derive(Serialize, Clone, Default)]
pub struct Status {
    pub has_client_id: bool,
    /// ログインなしで使っているか(data/client_secret.txt が有る)。このときは logged_in は false のまま。
    pub no_login: bool,
    pub logged_in: bool,
    pub login: String,
    pub scanning: bool,
    pub pages: u32,
    pub kept: usize,
    pub last_scan_at: i64,
    pub last_scan_secs: i64,
    /// 起動時に読み込んだ前回結果の保存時刻。まだ今の起動で取得が終わっていないときに、
    /// 「いつの結果を表示しているか」を画面へ出すために使う。
    pub cache_at: i64,
    pub last_error: String,
    pub next_scan_at: i64,
    pub stopped_early: bool,
    pub lowest_viewers: Option<u32>,
    pub rate_limit: Option<i64>,
    pub rate_remaining: Option<i64>,
    pub followed_count: usize,
    pub data_dir: String,
    /// 自分(ログイン中のアカウント)が配信中か。最後に確かめられた値。
    pub self_live: bool,
    /// 自分が配信中のため、通知を止めているか。
    pub quiet_now: bool,
    /// 自動更新がオフのあいだに、取得する中身が変わる設定(言語・視聴者数・除外など)を変えた。
    /// 次の取得が終わるまで、画面で「更新」を促す。
    pub needs_refresh: bool,
}

#[derive(Default)]
pub struct Inner {
    /// 直近の取得で見つかった配信(視聴者数の範囲内か「好き」で、除外ジャンルでないもの)
    pub latest: Vec<HelixStream>,
    /// ♥ の配信で、通知済みの配信 ID と時刻。取得で一度見落としても同じ配信を二度知らせない。
    pub announced: HashMap<String, i64>,
    /// フォロー中のカテゴリ・タグで、通知済みの配信 ID と時刻。announced と同じ考え方。
    pub cat_announced: HashMap<String, i64>,
    /// フォロー一覧の内容を表す文字列。変わった直後の取得ではカテゴリ通知を出さない。
    pub last_follow_key: String,
    /// カテゴリ・タグから探しているときの対象(表示だけの絞り込み。設定には保存しない)。
    pub browse_game: Option<crate::settings::Game>,
    pub browse_tag: Option<String>,
    pub followed: HashSet<String>,
    pub followed_at: i64,
    pub first_seen: HashMap<String, i64>,
    pub status: Status,
    pub scans_since_launch: u32,
    pub last_crawl_key: String,
    pub last_prune: i64,
    /// 取得の失敗が続いた回数(ログイン切れは除く)。成功で 0 に戻す。
    pub fail_streak: u32,
    /// 一覧のランダム順の種。取得を始めるたびに変える(0 はまだ決めていない)。
    pub shuffle_seed: u64,
}

/// ランダム順の新しい種(0 にはしない)。
pub fn new_shuffle_seed() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    (nanos ^ 0x5851_f42d_4c95_7f2d) | 1
}

pub struct AppState {
    pub data_dir: PathBuf,
    pub tw: Arc<Twitch>,
    pub db: Db,
    pub settings: Mutex<Settings>,
    pub inner: Mutex<Inner>,
    pub wake: tokio::sync::Notify,
    /// 更新ボタン・トレイの「今すぐ更新」・ログイン直後に立てる。自動更新がオフでも、立っていれば1回取得する。
    pub manual_scan: std::sync::atomic::AtomicBool,
}

impl AppState {
    pub fn settings_path(&self) -> PathBuf {
        self.data_dir.join("settings.json")
    }
    pub fn settings(&self) -> Settings {
        self.settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
    /// 手動の取得を頼む(自動更新のオン・オフに関わらず、1回取得する)。
    pub fn request_scan(&self) {
        self.manual_scan
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.wake.notify_one();
    }
    pub fn baseline_at(&self) -> i64 {
        self.db
            .meta_get("baseline_at")
            .and_then(|v| v.parse().ok())
            .unwrap_or(i64::MAX)
    }
}

pub struct Ctx<'a> {
    pub s: &'a Settings,
    pub marks: &'a HashMap<String, i32>,
    pub followed: &'a HashSet<String>,
}

/// 「好きなカテゴリで検索」が効いているか。フォロー中のカテゴリが空のときは効かせない
/// (黙って 0 件にならないようにし、そのあいだは全体から探す。画面側には注意を出す)。
pub fn fav_filter_active(s: &Settings) -> bool {
    s.fav_only && !s.followed_games.is_empty()
}

/// 除外したカテゴリー・カテゴリ未設定の扱い。履歴に残すかどうかもこれで決める。
pub fn base_ok(st: &HelixStream, s: &Settings) -> bool {
    if s.excluded_games
        .iter()
        .any(|g| g.id == st.game_id && !st.game_id.is_empty())
    {
        return false;
    }
    if st.game_id.is_empty() && (s.hide_no_category || fav_filter_active(s)) {
        return false;
    }
    if fav_filter_active(s) && !s.followed_games.iter().any(|g| g.id == st.game_id) {
        return false;
    }
    true
}

pub fn has_tag(st: &HelixStream, tag: &str) -> bool {
    st.tags
        .as_ref()
        .map(|ts| ts.iter().any(|t| t.to_lowercase() == tag.to_lowercase()))
        .unwrap_or(false)
}

/// 一覧に出すか。通知もこれを通ったものだけ。
pub fn matches(st: &HelixStream, c: &Ctx) -> bool {
    if !base_ok(st, c.s) {
        return false;
    }
    let mark = c.marks.get(&st.user_id).copied().unwrap_or(0);
    if mark < 0 {
        return false;
    }
    if c.s.hide_followed && c.followed.contains(&st.user_id) {
        return false;
    }
    if c.s.exclude_tags.iter().any(|t| has_tag(st, t)) {
        return false;
    }
    let liked = mark > 0;
    if !liked {
        if st.viewer_count < c.s.min_viewers || st.viewer_count > c.s.max_viewers {
            return false;
        }
        if !c.s.include_tags.is_empty() && !c.s.include_tags.iter().any(|t| has_tag(st, t)) {
            return false;
        }
    }
    true
}

pub fn emit_status(app: &AppHandle, state: &AppState) {
    let st = {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let r = state.tw.rate();
        inner.status.rate_limit = r.limit;
        inner.status.rate_remaining = r.remaining;
        inner.status.has_client_id = state.tw.has_client_id();
        inner.status.no_login = state.tw.no_login();
        inner.status.followed_count = inner.followed.len();
        inner.status.data_dir = state.data_dir.display().to_string();
        inner.status.clone()
    };
    let _ = app.emit("status", st);
}

/// 本人の操作ではなくログインが切れたときに、一度だけ通知する。
fn notify_login_lost(state: &AppState) {
    let s = state.settings();
    let hour = chrono::Local::now().hour() as u8;
    let quiet = if s.quiet_start <= s.quiet_end {
        hour >= s.quiet_start && hour < s.quiet_end
    } else {
        hour >= s.quiet_start || hour < s.quiet_end
    };
    // 静かにする時間(通知なし)のあいだは、印を残したまま待つ。明けたあとの確認
    // (1 時間ごと・取得のたび)で通知する。前は印を消していたので、朝になっても知らされなかった。
    if quiet && s.quiet_mode == "all" {
        return;
    }
    if state.tw.take_lost() {
        log("ログインが切れたことを通知しました");
        toast(
            "配信者さがし: ログインが切れました".into(),
            "配信の一覧を取れなくなりました。アプリを開いて、もう一度ログインしてください。".into(),
        );
    }
}

/// 自分が今配信しているか。確かめられなかったときは None(前の値をそのまま使う)。
async fn check_self_live(state: &AppState) -> Option<bool> {
    let (uid, _) = state.tw.user().await?;
    match state.tw.get("streams", &[("user_id", uid)]).await {
        Ok(v) => Some(v["data"].as_array().map(|a| !a.is_empty()).unwrap_or(false)),
        Err(e) => {
            log(&format!("自分の配信中かを確かめられませんでした: {e}"));
            None
        }
    }
}

async fn refresh_login_status(app: &AppHandle, state: &AppState) {
    notify_login_lost(state);
    let user = state.tw.user().await;
    {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.status.logged_in = user.is_some();
        inner.status.login = user.map(|u| u.1).unwrap_or_default();
    }
    emit_status(app, state);
}

/// カテゴリ並列取得の同時実行数。Helix のバケット(アプリ用は 800 回/分)に対して
/// 余裕を持たせた値。実際の制御は pace() と 429 リトライが担う。
const SWEEP_CONCURRENCY: usize = 10;
/// 前回の結果で多かったカテゴリを sweep 対象に含める上限。
/// 前回の候補 約3000件の分布では、上位200カテゴリで約8割を占める。
const HISTORY_TARGET_CAP: usize = 200;

/// 並列取得の共有先。見つけた配信・ページ数・画面への反映を一手に担う。
struct ScanSink {
    app: AppHandle,
    state: Arc<AppState>,
    s: Settings,
    marks: Arc<HashMap<String, i32>>,
    found: Mutex<HashMap<String, HelixStream>>,
    pages: std::sync::atomic::AtomicU32,
    last_publish: Mutex<std::time::Instant>,
}

impl ScanSink {
    fn add_page(&self, data: &[HelixStream], liked: &HashSet<String>) {
        {
            let mut found = self
                .found
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for d in data {
                let in_range =
                    d.viewer_count >= self.s.min_viewers && d.viewer_count <= self.s.max_viewers;
                if in_range || liked.contains(&d.user_id) {
                    found.insert(d.user_id.clone(), d.clone());
                }
            }
        }
        self.pages
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// その時点までの結果を一覧へ反映する。force でなければ 600ms に1回まで。
    fn publish(&self, force: bool) {
        {
            let mut lp = self
                .last_publish
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !force && lp.elapsed() < Duration::from_millis(600) {
                return;
            }
            *lp = std::time::Instant::now();
        }
        let snapshot: Vec<HelixStream> = {
            let found = self
                .found
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            found
                .values()
                .filter(|st| {
                    base_ok(st, &self.s) && self.marks.get(&st.user_id).copied().unwrap_or(0) >= 0
                })
                .cloned()
                .collect()
        };
        {
            let mut inner = self
                .state
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.status.pages = self.pages.load(std::sync::atomic::Ordering::Relaxed);
            inner.status.kept = snapshot.len();
            inner.latest = snapshot;
        }
        emit_status(&self.app, &self.state);
        let _ = self.app.emit("streams-updated", ());
    }
}

struct ChainStats {
    stopped_early: bool,
    lowest: Option<u32>,
}

/// 1本のクエリチェーン(Get Streams)を最後まで(または視聴者数が下限を下回るまで)めくる。
/// publish_every > 0 のときは、そのページ数ごとに途中経過を一覧へ反映する。
async fn run_chain(
    tw: &crate::twitch::Twitch,
    base: Vec<(String, String)>,
    s: &Settings,
    liked: &HashSet<String>,
    sink: &ScanSink,
    publish_every: u32,
) -> Result<ChainStats, String> {
    let mut after: Option<String> = None;
    let mut pages = 0u32;
    let mut stopped_early = false;
    let mut lowest: Option<u32> = None;
    loop {
        let mut q: Vec<(&str, String)> =
            base.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        if let Some(a) = &after {
            q.push(("after", a.clone()));
        }
        let v = tw.get("streams", &q).await?;
        pages += 1;
        let (data, bad) = crate::twitch::parse_streams(&v["data"]);
        if bad > 0 {
            log(&format!(
                "配信の一覧のうち {bad} 件を読み取れなかったので、飛ばしました(ほかの {} 件は使います)",
                data.len()
            ));
        }
        let raw_len = v["data"].as_array().map(|a| a.len()).unwrap_or(0);
        let all_below = !data.is_empty() && data.iter().all(|d| d.viewer_count < s.min_viewers);
        for d in data.iter() {
            lowest = Some(lowest.map_or(d.viewer_count, |l| l.min(d.viewer_count)));
        }
        sink.add_page(&data, liked);
        if publish_every > 0 && pages.is_multiple_of(publish_every) {
            sink.publish(false);
        }
        after = v["pagination"]["cursor"]
            .as_str()
            .filter(|c| !c.is_empty())
            .map(|c| c.to_string());
        // 最後のページかは、読めた件数ではなく、届いた件数で決める(全部読めなかったページで止めないように)
        if raw_len == 0 || after.is_none() {
            break;
        }
        if s.min_viewers > 0 && all_below {
            stopped_early = true;
            break;
        }
        if pages >= 3000 {
            log("ページ数が多すぎるため途中で止めました");
            break;
        }
        // ページ間の待ちは置かない。呼べる回数の管理は pace() と 429 のリトライが担う。
    }
    Ok(ChainStats {
        stopped_early,
        lowest,
    })
}

fn base_query(s: &Settings) -> Vec<(String, String)> {
    let mut base: Vec<(String, String)> = vec![("first".into(), "100".into())];
    for l in s.query_languages() {
        base.push(("language".into(), l));
    }
    base
}

/// 取得の本体。まず対象カテゴリを並列に拾い(sweep)、そのあと従来の全体チェーンを
/// 裏で回してカテゴリ外の配信も拾い切る(fallback)。fav 検索のときは対象が
/// フォロー中のカテゴリに限られるので、sweep のみで全体チェーンは回さない。
async fn crawl(
    app: &AppHandle,
    state: &Arc<AppState>,
    s: &Settings,
    liked: &HashSet<String>,
    marks: &HashMap<String, i32>,
) -> Result<(Vec<HelixStream>, u32, bool, Option<u32>), String> {
    let sink = Arc::new(ScanSink {
        app: app.clone(),
        state: state.clone(),
        s: s.clone(),
        marks: Arc::new(marks.clone()),
        found: Mutex::new(HashMap::new()),
        pages: std::sync::atomic::AtomicU32::new(0),
        // Windows の起動の直後は 10 秒を引けないことがあるので、そのときは今の時刻にする
        last_publish: Mutex::new(
            std::time::Instant::now()
                .checked_sub(Duration::from_secs(10))
                .unwrap_or_else(std::time::Instant::now),
        ),
    });
    let liked = Arc::new(liked.clone());
    let fav_mode = fav_filter_active(s);

    // ---- sweep の対象カテゴリを決める(優先順) ----
    let mut targets: Vec<String> = vec![];
    let push_target = |targets: &mut Vec<String>, id: &str| {
        if !id.is_empty() && !targets.iter().any(|t| t == id) {
            targets.push(id.to_string());
        }
    };
    if fav_mode {
        for g in s.followed_games.iter().take(100) {
            push_target(&mut targets, &g.id);
        }
    } else {
        // フォロー中のカテゴリを最優先に拾う
        for g in s.followed_games.iter() {
            push_target(&mut targets, &g.id);
        }
        // 前回の結果で関連配信が多かったカテゴリ(上位 HISTORY_TARGET_CAP 件)。
        // 小規模配信は人気上位のゲーム以外にも広く散らばっているため、
        // 前回の実績を使うのが一番確実に対象層へ届く。
        {
            let prev = {
                state
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .latest
                    .clone()
            };
            let mut counts: HashMap<&str, usize> = HashMap::new();
            for st in &prev {
                if !st.game_id.is_empty() {
                    *counts.entry(st.game_id.as_str()).or_default() += 1;
                }
            }
            let mut pairs: Vec<(&str, usize)> = counts.into_iter().collect();
            pairs.sort_by(|a, b| b.1.cmp(&a.1));
            for (gid, _) in pairs.into_iter().take(HISTORY_TARGET_CAP) {
                push_target(&mut targets, gid);
            }
        }
        // 人気上位のカテゴリ(カテゴリー一覧と同じ取得)
        match state.tw.top_games().await {
            Ok(v) => {
                if let Some(arr) = v["data"].as_array() {
                    for g in arr {
                        if let Some(id) = g["id"].as_str() {
                            push_target(&mut targets, id);
                        }
                    }
                }
            }
            Err(e) => log(&format!("人気カテゴリの取得に失敗: {e}")),
        }
        // 除外カテゴリは拾っても全て落ちるので、対象から外して無駄な呼び出しを減らす
        targets.retain(|id| !s.excluded_games.iter().any(|g| &g.id == id));
    }

    // ---- sweep: カテゴリごとのチェーンを並列に走らせる ----
    let sem = Arc::new(tokio::sync::Semaphore::new(SWEEP_CONCURRENCY));
    let mut handles = vec![];
    for gid in targets {
        let (tw, sink2, sem2, s2, liked2) = (
            state.tw.clone(),
            sink.clone(),
            sem.clone(),
            s.clone(),
            liked.clone(),
        );
        handles.push(tokio::spawn(async move {
            let _permit = sem2.acquire().await.map_err(|e| e.to_string())?;
            let mut base = base_query(&s2);
            base.push(("game_id".into(), gid));
            let r = run_chain(&tw, base, &s2, &liked2, &sink2, 0).await;
            sink2.publish(false);
            r
        }));
    }
    let mut stopped_early = false;
    let mut lowest: Option<u32> = None;
    let mut sweep_errors = 0usize;
    for h in handles {
        match h.await {
            Ok(Ok(st)) => {
                stopped_early |= st.stopped_early;
                lowest = match (lowest, st.lowest) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
            Ok(Err(e)) if e == NOT_LOGGED_IN => return Err(e),
            Ok(Err(e)) => {
                sweep_errors += 1;
                log(&format!("カテゴリ取得の一部に失敗: {e}"));
            }
            Err(e) => {
                sweep_errors += 1;
                log(&format!("カテゴリ取得タスクに失敗: {e}"));
            }
        }
    }
    sink.publish(true);

    // ---- fallback: 従来の全体チェーンを裏で回し、カテゴリ外も拾い切る ----
    if !fav_mode {
        match run_chain(&state.tw, base_query(s), s, &liked, &sink, 5).await {
            Ok(st) => {
                stopped_early = st.stopped_early;
                lowest = st.lowest;
            }
            Err(e) if e == NOT_LOGGED_IN => return Err(e),
            // 全体の取得が途中で失敗しても、それまでに集めた分があれば、それで記録・通知を続ける
            Err(e)
                if !sink
                    .found
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_empty() =>
            {
                log(&format!(
                    "全体の取得が途中で失敗しました。取れた分で続けます: {e}"
                ));
            }
            Err(e) => return Err(e),
        }
        sink.publish(true);
    } else if sweep_errors > 0 {
        log(&format!(
            "カテゴリ取得で {sweep_errors} 件の失敗がありました"
        ));
    }

    let pages = sink.pages.load(std::sync::atomic::Ordering::Relaxed);
    let found: Vec<HelixStream> = sink
        .found
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .values()
        .cloned()
        .collect();
    Ok((found, pages, stopped_early, lowest))
}

pub async fn run_scan(app: &AppHandle, state: &Arc<AppState>) {
    if !state.tw.has_client_id() {
        return;
    }
    if !state.tw.no_login() && state.tw.user().await.is_none() {
        refresh_login_status(app, state).await;
        return;
    }
    {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.status.scanning {
            return;
        }
        inner.status.scanning = true;
        inner.shuffle_seed = new_shuffle_seed();
        inner.status.pages = 0;
        inner.status.kept = 0;
        inner.status.last_error.clear();
    }
    emit_status(app, state);
    let started = now();
    let s = state.settings();
    let result = do_scan(app, state, &s).await;
    {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.status.scanning = false;
        inner.status.last_scan_secs = now() - started;
        match &result {
            Ok(()) => {
                inner.status.last_scan_at = now();
                inner.status.needs_refresh = false;
            }
            Err(e) if e == NOT_LOGGED_IN => {
                inner.status.last_error =
                    "ログインが切れました。もう一度ログインしてください。".into()
            }
            Err(e) => inner.status.last_error = e.clone(),
        }
    }
    if let Err(e) = &result {
        log(&format!("取得に失敗: {e}"));
    }
    // ログイン切れ以外の失敗が3回続いたら、一度だけ知らせる(通信が戻れば数え直す)
    let streak_alert = {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &result {
            Ok(()) => {
                inner.fail_streak = 0;
                None
            }
            Err(e) if e == NOT_LOGGED_IN => None,
            Err(e) => {
                inner.fail_streak += 1;
                (inner.fail_streak == 3).then(|| e.clone())
            }
        }
    };
    if let Some(e) = streak_alert {
        toast(
            "配信者さがし: 取得の失敗が続いています".into(),
            format!(
                "3 回続けて配信の一覧を取れませんでした。{}",
                e.chars().take(120).collect::<String>()
            ),
        );
    }
    refresh_login_status(app, state).await;
    let _ = app.emit("streams-updated", ());
}

async fn do_scan(app: &AppHandle, state: &Arc<AppState>, s: &Settings) -> Result<(), String> {
    let scan_start = now();
    let marks = state.db.marks();
    let liked: HashSet<String> = marks
        .iter()
        .filter(|(_, m)| **m > 0)
        .map(|(k, _)| k.clone())
        .collect();
    // フォロー中は1時間ごとに取り直す。取り直す回は、取得(crawl)と並行して行う
    let need_followed = {
        let inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // ログインなしでは、フォロー中は取れない(本人のトークンが要る)
        !state.tw.no_login() && now() - inner.followed_at > 3600
    };
    let followed_fut = async {
        if need_followed {
            Some(state.tw.followed_ids().await)
        } else {
            None
        }
    };
    let (followed_res, crawl_res) =
        tokio::join!(followed_fut, crawl(app, state, s, &liked, &marks));
    if let Some(res) = followed_res {
        match res {
            Ok(f) => {
                let mut inner = state
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                inner.followed = f;
                inner.followed_at = now();
            }
            Err(e) if e == NOT_LOGGED_IN => return Err(e),
            Err(e) => log(&format!("フォロー中の取得に失敗: {e}")),
        }
    }
    let (streams, pages, stopped_early, lowest) = crawl_res?;

    // 除外したカテゴリー・非表示にしたチャンネルを除いて、履歴に残す
    let kept: Vec<HelixStream> = streams
        .into_iter()
        .filter(|st| base_ok(st, s) && marks.get(&st.user_id).copied().unwrap_or(0) >= 0)
        .collect();
    let refs: Vec<&HelixStream> = kept.iter().collect();
    let t = now();
    let (new_ids, first_seen) = state.db.record_scan(&refs, t)?;

    let crawl_key = s.crawl_key();
    let follow_key = {
        let mut parts: Vec<&str> = s.followed_games.iter().map(|g| g.id.as_str()).collect();
        parts.extend(s.followed_tags.iter().map(|t| t.as_str()));
        parts.join(",")
    };
    let (first_scan, key_changed, mut announced, mut cat_announced, followed, follow_changed) = {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            inner.scans_since_launch == 0,
            inner.last_crawl_key != crawl_key,
            std::mem::take(&mut inner.announced),
            std::mem::take(&mut inner.cat_announced),
            inner.followed.clone(),
            inner.last_follow_key != follow_key,
        )
    };
    announced.retain(|_, at| t - *at < 12 * 3600);
    cat_announced.retain(|_, at| t - *at < 12 * 3600);
    if state.db.meta_get("baseline_at").is_none() {
        state.db.meta_set("baseline_at", &t.to_string());
    }

    // 自分が配信中か(通知を止める・間隔を延ばす設定のどちらかがオンのときだけ確かめる)。
    // 確かめられなかったときは前の値を使う(配信中に誤って音声が流れないように)。
    let self_live = if s.live_quiet || s.live_slow {
        match check_self_live(state).await {
            Some(v) => v,
            None => {
                state
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .status
                    .self_live
            }
        }
    } else {
        false
    };
    let quiet = self_live && s.live_quiet;
    {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.status.self_live = self_live;
        inner.status.quiet_now = quiet;
    }

    // 通知。起動直後の1回目は出さない(すでに配信中の人は一覧で見られるため)。
    // 自分の配信中で通知を止めているときも、「知らせ済み」には記録する
    // (配信を終えたあとに、配信中に始まった分がまとめて鳴らないように)。
    // 「新しく見つかった」は条件を変えた直後も出さない(今配信中の人が全部「新しく」見えるため)。
    {
        let ctx = Ctx {
            s,
            marks: &marks,
            followed: &followed,
        };
        let mut fav_started: Vec<&HelixStream> = vec![];
        let mut newly: Vec<&HelixStream> = vec![];
        let mut cat_started: Vec<&HelixStream> = vec![];
        for st in kept.iter().filter(|st| matches(st, &ctx)) {
            let liked = marks.get(&st.user_id).copied().unwrap_or(0) > 0;
            if liked {
                if !announced.contains_key(&st.id) {
                    announced.insert(st.id.clone(), t);
                    if !first_scan {
                        fav_started.push(st);
                    }
                }
            } else if !first_scan && !key_changed && new_ids.contains(&st.user_id) {
                newly.push(st);
            }
            // フォロー中のカテゴリ・タグで始まった配信。♥ とは別に数え、
            // 通知のオンオフに関わらず「知らせ済み」には記録する(後からオンにした直後にまとめて鳴らないように)。
            // フォロー内容を変えた直後の取得では出さない(今やっている人が全部「始まった」ように見えるため)。
            if !liked
                && (s.followed_games.iter().any(|g| g.id == st.game_id)
                    || s.followed_tags.iter().any(|tg| has_tag(st, tg)))
                && !cat_announced.contains_key(&st.id)
            {
                cat_announced.insert(st.id.clone(), t);
                if s.notify_followed_cat && !first_scan && !follow_changed {
                    cat_started.push(st);
                }
            }
        }
        if !first_scan {
            log(&format!(
                "通知{}: ♥ {} 人, 新しく見つかった {} 人, フォロー中のカテゴリ {} 人",
                if quiet {
                    "(自分の配信中のため止めました)"
                } else {
                    ""
                },
                fav_started.len(),
                newly.len(),
                cat_started.len()
            ));
            if !quiet {
                notify(state, s, &fav_started, &newly, &cat_started);
            }
        }
    }

    {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.announced = announced;
        inner.cat_announced = cat_announced;
        inner.latest = kept;
        inner.first_seen = first_seen;
        inner.scans_since_launch += 1;
        inner.last_crawl_key = crawl_key;
        inner.last_follow_key = follow_key;
        inner.status.pages = pages;
        inner.status.kept = inner.latest.len();
        inner.status.stopped_early = stopped_early;
        inner.status.lowest_viewers = lowest;
    }
    // 次回の起動時に、取得を待たずに一覧を出せるよう結果を残す
    {
        let inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        save_last_streams(&state.data_dir, &inner.latest, &inner.first_seen);
    }
    {
        let (ch, se) = state.db.counts();
        let r = state.tw.rate();
        let inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        log(&format!(
            "取得完了: {pages} ページ, {} 秒, 候補 {} 件, 初めて見た {} 人, 下限で打ち切り {}, 最小の視聴者数 {:?}, 呼べる回数 {:?}/{:?}, 履歴 チャンネル {ch} 件・配信 {se} 件",
            now() - scan_start,
            inner.latest.len(),
            new_ids.len(),
            stopped_early,
            lowest,
            r.remaining,
            r.limit
        ));
    }

    // 古い履歴の整理(前の整理から 1 時間たっていれば)
    prune_history(state, false);
    Ok(())
}

/// 設定の「履歴を残す期間」を過ぎた記録を消す。期限なしのときは何もしない。
/// 起動時・1 時間ごと・取得のあとに呼ぶ。force でなければ、前の整理から 1 時間たつまで何もしない。
pub fn prune_history(state: &AppState, force: bool) {
    // 設定を読めずに既定の値で始めたときは、消さない(長く残す設定だった履歴を守る)
    if crate::settings::load_failed() {
        return;
    }
    let t = now();
    {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !force && t - inner.last_prune < 3600 {
            return;
        }
        inner.last_prune = t;
    }
    if let Some(keep) = state.settings().retention_secs() {
        state.db.prune(keep, t);
    }
}

/// 設定は 7 日分、履歴は 3 日分
const BACKUP_KEEP_SETTINGS: usize = 7;
const BACKUP_KEEP_HISTORY: usize = 3;

/// 1 日に 1 回、data\backup に設定と履歴の控えを作る。
/// 設定が壊れたり、間違えて消したりしたときに、前の日の状態へ戻せるようにする
/// (除外したカテゴリーなどは、手で入れ直すと手間がかかるため)。
/// 起動を遅らせないよう、起動時ではなく 1 時間ごとの確認(validate_loop)で作る。
/// 設定を読めずに始めた起動では作らない(既定の値の起動で、良い控えを古い順に押し出さないように)。
fn backup_daily(state: &AppState) {
    if crate::settings::load_failed() {
        return;
    }
    let dir = state.data_dir.join("backup");
    let day = chrono::Local::now().format("%Y%m%d").to_string();
    let settings_to = dir.join(format!("settings-{day}.json"));
    let history_to = dir.join(format!("history-{day}.db"));
    if settings_to.exists() && history_to.exists() {
        return;
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log(&format!("控えのフォルダを作れませんでした: {e}"));
        return;
    }
    let settings_from = state.data_dir.join("settings.json");
    if !settings_to.exists() && settings_from.exists() {
        // 写しているあいだに設定の保存が重なると、置き換えが失敗することがあるので、設定のロックを握って写す
        let _saving = state
            .settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(e) = std::fs::copy(&settings_from, &settings_to) {
            log(&format!("設定の控えを作れませんでした: {e}"));
        }
    }
    if !history_to.exists() {
        // 書き出しの途中で止まっても、半端なファイルを控えと取り違えないように、別の名前に書いてから付け替える
        let tmp = dir.join(format!("history-{day}.db.tmp"));
        let _ = std::fs::remove_file(&tmp);
        match state.db.backup_to(&tmp) {
            Ok(()) => {
                if let Err(e) = std::fs::rename(&tmp, &history_to) {
                    log(&format!("履歴の控えを作れませんでした: {e}"));
                }
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                log(&format!("履歴の控えを作れませんでした: {e}"));
            }
        }
    }
    remove_old_backups(&dir, "settings-", ".json", BACKUP_KEEP_SETTINGS);
    remove_old_backups(&dir, "history-", ".db", BACKUP_KEEP_HISTORY);
}

/// 名前が prefix で始まり suffix で終わる控えのうち、新しいほうから keep 個を残して消す。
/// 名前に日付(YYYYMMDD)が入っているので、名前の順が日付の順になる。
fn remove_old_backups(dir: &std::path::Path, prefix: &str, suffix: &str, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(prefix) && n.ends_with(suffix))
        .collect();
    names.sort();
    let extra = names.len().saturating_sub(keep);
    for n in names.into_iter().take(extra) {
        if let Err(e) = std::fs::remove_file(dir.join(&n)) {
            log(&format!("古い控え {n} を消せませんでした: {e}"));
        }
    }
}

/// Windows の通知を出す。
/// インストーラーで入れていないアプリは、自分の名前で通知を出しても Windows に表示されないことがあるため、
/// 送り主を Windows の標準(PowerShell)にして出す。
pub fn toast(title: String, body: String) {
    std::thread::spawn(move || {
        if let Err(e) = notify_rust::Notification::new()
            .summary(&title)
            .body(&body)
            .show()
        {
            log(&format!("通知を出せませんでした: {e}"));
        }
    });
}

// 通知の音声。アプリには音源を入れていない。利用者が data/sounds に、決まった名前の WAV を置くと鳴る。
// 枠は通知の種類ごとに 1 つ。ファイルが無い枠は鳴らさない(Windows の通知の音だけになる)。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    Fav,
    New,
    Cat,
    Test,
}

impl Sound {
    pub const ALL: [Sound; 4] = [Sound::Fav, Sound::New, Sound::Cat, Sound::Test];

    pub fn file_name(self) -> &'static str {
        match self {
            Sound::Fav => "fav-start.wav",
            Sound::New => "new-streamer.wav",
            Sound::Cat => "category-start.wav",
            Sound::Test => "notify-test.wav",
        }
    }

    /// 画面に出す、枠の名前。
    pub fn label(self) -> &'static str {
        match self {
            Sound::Fav => "♥ の配信者が配信を始めた",
            Sound::New => "新しく見つかった",
            Sound::Cat => "フォロー中のカテゴリ・タグで配信が始まった",
            Sound::Test => "通知のテスト",
        }
    }
}

pub fn sounds_dir(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("sounds")
}

/// 再生中は重ねないための門番。true のあいだは新しい再生を始めない。
static SOUND_PLAYING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 通知の音声を鳴らす。枠に音源が無いとき、すでに再生中のときは、何もせずに帰る。
/// 再生は Windows 標準の System.Media.SoundPlayer(PowerShell 経由)で行い、追加の依存は持たない。
pub fn play_sound(data_dir: &std::path::Path, sound: Sound) {
    use std::sync::atomic::Ordering;
    let path = sounds_dir(data_dir).join(sound.file_name());
    if !path.is_file() {
        return;
    }
    if SOUND_PLAYING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        use std::os::windows::process::CommandExt;
        // 途中でパニックしても、再生中の印を必ず戻す(戻らないと、以後は音が鳴らなくなる)
        struct Release;
        impl Drop for Release {
            fn drop(&mut self) {
                SOUND_PLAYING.store(false, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let _release = Release;
        // パスは環境変数で渡す(日本語パスや引用符のエスケープを避けるため)。
        // CREATE_NO_WINDOW: 通知のたびにコンソール窓が出ないようにする。
        let child = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "(New-Object System.Media.SoundPlayer $env:TSF_SOUND_PATH).PlaySync()",
            ])
            .env("TSF_SOUND_PATH", &path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn();
        match child {
            Err(e) => log(&format!("通知の音声を再生できませんでした: {e}")),
            Ok(child) => match wait_or_kill(child, SOUND_TIMEOUT) {
                Ok(Some(st)) if st.success() => {}
                Ok(Some(st)) => log(&format!(
                    "通知の音声を再生できませんでした(終了コード {})",
                    st.code().map_or("なし".into(), |c| c.to_string())
                )),
                Ok(None) => log(&format!(
                    "通知の音声の再生が {} 秒で終わらなかったので、止めました",
                    SOUND_TIMEOUT.as_secs()
                )),
                Err(e) => log(&format!("通知の音声の再生を見届けられませんでした: {e}")),
            },
        }
    });
}

/// 通知の音声を待つ上限。前は上限が無く、PowerShell が戻らないと以後ずっと音が鳴らなかった。
const SOUND_TIMEOUT: Duration = Duration::from_secs(30);

/// 子のプロセスを上限まで待つ。終われば終了の状態を、上限を過ぎたら止めて None を返す。
fn wait_or_kill(
    mut child: std::process::Child,
    limit: Duration,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    let start = std::time::Instant::now();
    loop {
        if let Some(st) = child.try_wait()? {
            return Ok(Some(st));
        }
        if start.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn notify(
    state: &AppState,
    s: &Settings,
    fav: &[&HelixStream],
    newly: &[&HelixStream],
    cat: &[&HelixStream],
) {
    let hour = chrono::Local::now().hour() as u8;
    let quiet = if s.quiet_start <= s.quiet_end {
        hour >= s.quiet_start && hour < s.quiet_end
    } else {
        hour >= s.quiet_start || hour < s.quiet_end
    };
    if quiet && s.quiet_mode == "all" {
        return;
    }
    if s.notify_fav && !fav.is_empty() {
        for st in fav.iter().take(4) {
            let game = if st.game_name.is_empty() {
                "カテゴリなし"
            } else {
                &st.game_name
            };
            toast(
                format!("♥ {} が配信中", st.user_name),
                format!("{game} / {}", st.title.chars().take(80).collect::<String>()),
            );
        }
        if fav.len() > 4 {
            toast(
                "♥ 好きな配信者".into(),
                format!("ほかに {} 人が配信を始めました", fav.len() - 4),
            );
        }
    }
    if s.notify_new && !newly.is_empty() {
        let names: Vec<&str> = newly.iter().take(5).map(|s| s.user_name.as_str()).collect();
        let more = if newly.len() > 5 {
            format!(" ほか {} 人", newly.len() - 5)
        } else {
            String::new()
        };
        toast(
            format!("新しく見つかった配信者: {} 人", newly.len()),
            format!("{}{more}", names.join("、")),
        );
    }
    if s.notify_followed_cat && !cat.is_empty() {
        let names: Vec<&str> = cat.iter().take(5).map(|s| s.user_name.as_str()).collect();
        let more = if cat.len() > 5 {
            format!(" ほか {} 人", cat.len() - 5)
        } else {
            String::new()
        };
        toast(
            format!("フォロー中のカテゴリで配信開始: {} 人", cat.len()),
            format!("{}{more}", names.join("、")),
        );
    }
    // 音声は1回の取得につき1回だけ。♥ → 新しく見つかった → フォロー中のカテゴリ の順に優先する。
    // (♥ が複数人でも、音声が重なって鳴ることはない)
    if s.notify_sound && !(quiet && s.quiet_mode == "sound") {
        let sound = if s.notify_fav && !fav.is_empty() {
            Some(Sound::Fav)
        } else if s.notify_new && !newly.is_empty() {
            Some(Sound::New)
        } else if s.notify_followed_cat && !cat.is_empty() {
            Some(Sound::Cat)
        } else {
            None
        };
        if let Some(sound) = sound {
            play_sound(&state.data_dir, sound);
        }
    }
}

/// 常に動き続ける取得のループ。
pub async fn scan_loop(app: AppHandle, state: Arc<AppState>) {
    // 起動時のトークン確認(Twitch の決まり)
    if state.tw.has_client_id() {
        state.tw.validate().await;
    }
    refresh_login_status(&app, &state).await;
    loop {
        // 自動更新がオフのあいだは、手動で頼まれたときだけ取得する
        let manual = state
            .manual_scan
            .swap(false, std::sync::atomic::Ordering::SeqCst);
        if state.settings().auto_scan || manual {
            run_scan(&app, &state).await;
        } else {
            refresh_login_status(&app, &state).await;
        }
        let s = state.settings();
        let self_live = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .status
            .self_live;
        // 自分の配信中は、設定に応じて間隔を延ばす(短くはしない)
        let minutes = if s.live_slow && self_live {
            s.interval_min.max(s.live_interval_min)
        } else {
            s.interval_min
        };
        let interval = minutes as u64 * 60;
        let logged_in = state.tw.no_login() || state.tw.user().await.is_some();
        {
            let mut inner = state
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.status.next_scan_at = if logged_in && s.auto_scan {
                now() + interval as i64
            } else {
                0
            };
        }
        emit_status(&app, &state);
        if s.auto_scan {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(interval)) => {}
                _ = state.wake.notified() => {}
            }
        } else {
            state.wake.notified().await;
        }
    }
}

/// 1時間ごとのトークン確認(Twitch の決まり)と、古い履歴の整理。
/// 履歴の整理は、自動更新がオフで取得が走らないあいだも、ここで進める。
pub async fn validate_loop(app: AppHandle, state: Arc<AppState>) {
    loop {
        tokio::time::sleep(Duration::from_secs(3600)).await;
        prune_history(&state, true);
        backup_daily(&state);
        if state.tw.no_login() || state.tw.user().await.is_some() {
            state.tw.validate().await;
            refresh_login_status(&app, &state).await;
        }
        notify_login_lost(&state);
    }
}

pub fn load_settings(data_dir: &std::path::Path) -> Settings {
    settings::load(&data_dir.join("settings.json"))
}

/// 前回の取得結果の保存形式。起動直後に一覧を出すために使う。
#[derive(Serialize, Deserialize)]
struct LastStreams {
    streams: Vec<HelixStream>,
    first_seen: HashMap<String, i64>,
    /// 保存した時刻。表示中の結果の鮮度を画面へ出すために使う(旧形式には無いので default)。
    #[serde(default)]
    saved_at: i64,
}

pub fn save_last_streams(
    data_dir: &std::path::Path,
    streams: &[HelixStream],
    first_seen: &HashMap<String, i64>,
) {
    let v = LastStreams {
        streams: streams.to_vec(),
        first_seen: first_seen.clone(),
        saved_at: now(),
    };
    match serde_json::to_vec(&v) {
        Ok(b) => {
            if let Err(e) = crate::util::write_atomic(&data_dir.join("last_streams.json"), &b) {
                log(&format!("前回の結果の保存に失敗: {e}"));
            }
        }
        Err(e) => log(&format!("前回の結果の保存に失敗: {e}")),
    }
}

/// 前回の取得結果を読む。max_age(履歴を残す期間、秒)より古いものは使わずに消す。
pub fn load_last_streams(
    data_dir: &std::path::Path,
    max_age: Option<i64>,
) -> Option<(Vec<HelixStream>, HashMap<String, i64>, i64)> {
    let path = data_dir.join("last_streams.json");
    let s = std::fs::read_to_string(&path).ok()?;
    let v: LastStreams = serde_json::from_str(&s).ok()?;
    if let Some(max) = max_age {
        if now() - v.saved_at > max {
            if let Err(e) = std::fs::remove_file(&path) {
                log(&format!("古い前回の結果を消せませんでした: {e}"));
            }
            return None;
        }
    }
    Some((v.streams, v.first_seen, v.saved_at))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 試験ごとの空のフォルダ(ビルドの出力先の下に作る。ふだんのデータには触れない)
    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-data")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test dir");
        dir
    }

    #[test]
    fn old_backups_are_removed_by_date_order() {
        let dir = temp_dir("backup-rotate");
        for d in ["20261210", "20261211", "20261212", "20261213"] {
            std::fs::write(dir.join(format!("history-{d}.db")), b"x").unwrap();
        }
        std::fs::write(dir.join("settings-20261210.json"), b"{}").unwrap();
        remove_old_backups(&dir, "history-", ".db", 3);
        assert!(
            !dir.join("history-20261210.db").exists(),
            "いちばん古い控えを消す"
        );
        for d in ["20261211", "20261212", "20261213"] {
            assert!(dir.join(format!("history-{d}.db")).exists());
        }
        assert!(
            dir.join("settings-20261210.json").exists(),
            "ほかの種類の控えには触れない"
        );
    }

    #[test]
    fn history_backup_is_a_readable_db() {
        let dir = temp_dir("backup-db");
        let db = Db::open(&dir.join("history.db")).expect("open");
        let out = dir.join("copy.db");
        db.backup_to(&out).expect("backup");
        let copy = Db::open(&out).expect("open copy");
        assert_eq!(copy.counts(), db.counts());
    }

    fn stream_in(game_id: &str) -> HelixStream {
        HelixStream {
            id: "s1".into(),
            user_id: "u1".into(),
            user_login: "login".into(),
            user_name: "name".into(),
            game_id: game_id.into(),
            game_name: game_id.into(),
            title: String::new(),
            tags: None,
            viewer_count: 3,
            started_at: String::new(),
            language: "ja".into(),
            thumbnail_url: String::new(),
        }
    }

    fn game(id: &str) -> crate::settings::Game {
        crate::settings::Game {
            id: id.into(),
            name: id.into(),
            added_at: 0,
        }
    }

    #[test]
    fn narrowing_uses_followed_categories() {
        // オンでフォロー中のカテゴリがあるときは、その配信だけを残す(カテゴリなしも落とす)
        let on = Settings {
            fav_only: true,
            followed_games: vec![game("10")],
            ..Settings::default()
        };
        assert!(fav_filter_active(&on));
        assert!(base_ok(&stream_in("10"), &on));
        assert!(!base_ok(&stream_in("20"), &on));
        assert!(!base_ok(&stream_in(""), &on));
        // オンでもフォロー中のカテゴリが無いあいだは、絞らずに全体から探す
        let empty = Settings {
            fav_only: true,
            ..Settings::default()
        };
        assert!(!fav_filter_active(&empty));
        assert!(base_ok(&stream_in("20"), &empty));
        // オフのあいだは、フォローしていても絞らない。除外したカテゴリーは常に落とす
        let off = Settings {
            followed_games: vec![game("10")],
            excluded_games: vec![game("30")],
            ..Settings::default()
        };
        assert!(base_ok(&stream_in("20"), &off));
        assert!(!base_ok(&stream_in("30"), &off));
    }

    fn write_last_streams(dir: &std::path::Path, saved_at: i64) {
        let v = LastStreams {
            streams: vec![],
            first_seen: HashMap::new(),
            saved_at,
        };
        std::fs::write(
            dir.join("last_streams.json"),
            serde_json::to_vec(&v).expect("json"),
        )
        .expect("write");
    }

    #[test]
    fn last_streams_older_than_the_keep_period_are_dropped() {
        let dir = temp_dir("last-old");
        write_last_streams(&dir, now() - 86400 - 60);
        assert!(load_last_streams(&dir, Some(86400)).is_none());
        assert!(
            !dir.join("last_streams.json").exists(),
            "古い結果のファイルは消す"
        );
    }

    #[test]
    fn last_streams_inside_the_keep_period_or_with_no_limit_are_used() {
        let dir = temp_dir("last-new");
        write_last_streams(&dir, now() - 3600);
        assert!(load_last_streams(&dir, Some(86400)).is_some());
        // 期限なしなら、古くても使う
        write_last_streams(&dir, now() - 400 * 86400);
        assert!(load_last_streams(&dir, None).is_some());
    }

    #[test]
    fn every_sound_slot_has_its_own_wav_file_name() {
        let names: HashSet<&str> = Sound::ALL.iter().map(|s| s.file_name()).collect();
        assert_eq!(names.len(), Sound::ALL.len());
        assert!(names.iter().all(|n| n.ends_with(".wav")));
    }

    #[test]
    fn empty_sound_slot_plays_nothing() {
        let dir = temp_dir("sounds-empty");
        // 音源が無い枠では、再生中の印も立てない(次の再生を塞がない)
        play_sound(&dir, Sound::Fav);
        assert!(!SOUND_PLAYING.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn process_that_does_not_finish_is_stopped_at_the_limit() {
        use std::os::windows::process::CommandExt;
        // 戻ってこない再生の代わりに、5 秒かかる ping を 0.3 秒で止める
        let child = std::process::Command::new("ping")
            .args(["-n", "6", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .expect("spawn ping");
        let start = std::time::Instant::now();
        assert!(wait_or_kill(child, Duration::from_millis(300))
            .expect("wait")
            .is_none());
        assert!(start.elapsed() < Duration::from_secs(3), "上限で止まる");
        // すぐ終わるものは、終了の状態を返す
        let quick = std::process::Command::new("cmd")
            .args(["/C", "exit 3"])
            .creation_flags(0x0800_0000)
            .spawn()
            .expect("spawn cmd");
        let st = wait_or_kill(quick, Duration::from_secs(10))
            .expect("wait")
            .expect("finished");
        assert_eq!(st.code(), Some(3));
    }
}
