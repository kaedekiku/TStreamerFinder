use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Game {
    pub id: String,
    pub name: String,
    /// 登録した時刻(UNIX 秒)。「除外するジャンル」の一覧を新しい順に並べ、日時と NEW を出すのに使う。
    /// この項目ができる前に登録したものは 0(日時不明)。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub added_at: i64,
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}

/// 画面の「設定」で変えられる値。data/settings.json に保存する。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub search_open: bool,
    pub card_density: String,
    pub presets: Vec<SearchPreset>,
    pub quiet_start: u8,
    pub quiet_end: u8,
    pub quiet_mode: String,
    pub bookmarks: Vec<serde_json::Value>,
    /// 「好きなカテゴリで検索」の切り替え。オンのときだけ followed_games に絞って探す。
    /// 既定はオフで、そのときは常に全体から探す(旧 mode フィールドの置き換え。
    /// 旧 settings.json の "mode" は読み込み時に無視され、全体から探す扱いになる)。
    pub fav_only: bool,
    pub languages: Vec<String>,
    pub min_viewers: u32,
    pub max_viewers: u32,
    /// 前の版(0.1.0)の「好きなジャンル」。いまはフォロー中のカテゴリと同じものにしたので、
    /// 前の版の settings.json を読むためだけに残す。normalize で followed_games に移し、保存はしない。
    #[serde(skip_serializing)]
    pub fav_games: Vec<Game>,
    pub excluded_games: Vec<Game>,
    pub include_tags: Vec<String>,
    pub exclude_tags: Vec<String>,
    pub hide_followed: bool,
    pub hide_no_category: bool,
    pub interval_min: u32,
    pub notify_fav: bool,
    pub notify_new: bool,
    /// フォロー中のカテゴリ(ゲーム)。画面では「好きなカテゴリ」とも呼ぶ。
    /// 探すときのショートカット・優先表示・開始通知に使い、fav_only がオンのときは、ここに絞って探す。
    pub followed_games: Vec<Game>,
    /// フォロー中のタグ。include_tags(絞り込み)とは別物。
    pub followed_tags: Vec<String>,
    pub notify_followed_cat: bool,
    /// 通知に音声を付けるか。鳴らすのは、利用者が data/sounds に入れた音源。
    /// 取得のときの通知にだけ効く(設定の「通知のテスト」では、確認のため常に鳴らす)。
    pub notify_sound: bool,
    /// 履歴を残す日数(1 = 24 時間)。history_forever が true のときは使わない。
    pub history_days: u32,
    /// 履歴を期限なしで残す。
    pub history_forever: bool,
    /// 見た目。"system"(Windows の設定に合わせる)/ "light" / "dark"。
    pub theme: String,
    /// 自分が配信している間は、通知(音声を含む)を止める。
    pub live_quiet: bool,
    /// 自分が配信している間は、取得の間隔を live_interval_min 分に延ばす。
    pub live_slow: bool,
    pub live_interval_min: u32,
    /// 自動更新(interval_min 分ごとの取得)。オフのあいだは、更新ボタンを押したときだけ取得する。
    pub auto_scan: bool,
    /// 指定ブラウザの実行ファイルのフルパス。空なら、開く前の選択画面は出さず既定のブラウザで開く。
    pub browser_path: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SearchPreset {
    pub name: String,
    pub min_viewers: u32,
    pub max_viewers: u32,
    pub languages: Vec<String>,
    pub fav_only: bool,
    pub include_tags: Vec<String>,
    pub exclude_tags: Vec<String>,
    pub sort: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            search_open: false,
            card_density: "standard".into(),
            presets: vec![],
            quiet_start: 23,
            quiet_end: 7,
            quiet_mode: "sound".into(),
            bookmarks: vec![],
            fav_only: false,
            languages: vec!["ja".into(), "en".into(), "zh".into()],
            min_viewers: 1,
            max_viewers: 10,
            fav_games: vec![],
            excluded_games: vec![],
            include_tags: vec![],
            exclude_tags: vec![],
            hide_followed: true,
            hide_no_category: false,
            interval_min: 10,
            notify_fav: true,
            notify_new: true,
            followed_games: vec![],
            followed_tags: vec![],
            notify_followed_cat: true,
            notify_sound: true,
            history_days: 1,
            history_forever: false,
            theme: "system".into(),
            live_quiet: true,
            live_slow: false,
            live_interval_min: 30,
            auto_scan: false,
            browser_path: String::new(),
        }
    }
}

impl Settings {
    pub fn normalize(mut self) -> Self {
        self.quiet_start = self.quiet_start.min(23);
        self.quiet_end = self.quiet_end.min(23);
        if !matches!(self.quiet_mode.as_str(), "sound" | "all") {
            self.quiet_mode = "sound".into();
        }
        if !matches!(self.card_density.as_str(), "standard" | "compact" | "list") {
            self.card_density = "standard".into();
        }
        self.presets.retain(|p| !p.name.trim().is_empty());
        self.presets.truncate(50);
        let mut langs: Vec<String> = self
            .languages
            .iter()
            .map(|l| l.trim().to_lowercase())
            .filter(|l| !l.is_empty() && l.len() <= 10)
            .collect();
        // dedup() は連続した重複しか消さないため、HashSet で順序を保ったまま一意化する
        let mut seen = std::collections::HashSet::new();
        langs.retain(|l| seen.insert(l.clone()));
        if langs.is_empty() {
            langs.push("ja".into());
        }
        self.languages = langs;
        if self.min_viewers > self.max_viewers {
            std::mem::swap(&mut self.min_viewers, &mut self.max_viewers);
        }
        self.interval_min = self.interval_min.clamp(3, 180);
        self.history_days = self.history_days.clamp(1, 3650);
        if !matches!(self.theme.as_str(), "system" | "light" | "dark") {
            self.theme = "system".into();
        }
        self.live_interval_min = self.live_interval_min.clamp(3, 180);
        // パスをコピーしたときに付く前後の空白と引用符を外す。長すぎる値は設定として受け付けない。
        self.browser_path = self
            .browser_path
            .trim()
            .trim_matches('"')
            .trim()
            .chars()
            .take(1024)
            .collect();
        let clean = |v: &Vec<String>| {
            let mut out: Vec<String> = Vec::new();
            for t in v {
                let t = t.trim().trim_start_matches('#').to_string();
                if !t.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(&t)) {
                    out.push(t);
                }
            }
            out
        };
        self.include_tags = clean(&self.include_tags);
        self.exclude_tags = clean(&self.exclude_tags);
        // 前の版の「好きなジャンル」は、フォロー中のカテゴリの後ろに足す(重なりは、すぐ下で id ごとに1つにする)
        self.followed_games.append(&mut self.fav_games);
        // dedup_by も連続した重複しか消さないため、id で一意化する
        let mut seen_ids = std::collections::HashSet::new();
        self.excluded_games
            .retain(|g| seen_ids.insert(g.id.clone()));
        let ex: Vec<String> = self.excluded_games.iter().map(|g| g.id.clone()).collect();
        // フォロー中のカテゴリ・タグも同じ流儀で整える
        self.followed_tags = clean(&self.followed_tags);
        let mut seen_ids = std::collections::HashSet::new();
        self.followed_games
            .retain(|g| seen_ids.insert(g.id.clone()));
        // 除外したカテゴリーはフォローから外す
        self.followed_games.retain(|g| !ex.contains(&g.id));
        self.followed_games.truncate(100);
        self
    }

    /// Twitch に問い合わせる言語コード。中国語は zh と zh-hk の両方を見る。
    pub fn query_languages(&self) -> Vec<String> {
        let mut out = Vec::new();
        for l in &self.languages {
            if !out.contains(l) {
                out.push(l.clone());
            }
            if l == "zh" && !out.iter().any(|x| x == "zh-hk") {
                out.push("zh-hk".into());
            }
        }
        out.truncate(100);
        out
    }

    /// 履歴を残す長さ(秒)。期限なしのときは None。
    pub fn retention_secs(&self) -> Option<i64> {
        if self.history_forever {
            None
        } else {
            Some(self.history_days as i64 * 86400)
        }
    }

    /// 取得のしかたに関わる値。変わったら、すぐ取り直す。
    pub fn crawl_key(&self) -> String {
        // フォロー中のカテゴリは、絞り込みがオンのときだけ取得のしかたに関わる
        let favs: Vec<&str> = if self.fav_only {
            self.followed_games.iter().map(|g| g.id.as_str()).collect()
        } else {
            vec![]
        };
        let ex: Vec<&str> = self.excluded_games.iter().map(|g| g.id.as_str()).collect();
        format!(
            "{}|{}|{}|{}|{}|{}|{}",
            self.fav_only,
            self.languages.join(","),
            self.min_viewers,
            self.max_viewers,
            favs.join(","),
            ex.join(","),
            self.hide_no_category
        )
    }
}

/// 設定のファイルが有るのに読めず、既定の値で始めたときに立てる(アプリを終了するまで立てたまま)。
/// 立っているあいだは、設定を保存せず、履歴の整理と控えの作成もしない。
/// 既定の値で上書きすると元の設定を取り戻せなくなり、既定の「1 日」で長く残す設定だった履歴を消してしまうため。
static LOAD_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn load_failed() -> bool {
    LOAD_FAILED.load(std::sync::atomic::Ordering::SeqCst)
}

/// 設定を読む。ファイルが無ければ既定値。
/// ファイルはあるのに読めないときは、元の中身を settings.broken.json に残してから既定値で始める。
pub fn load(path: &Path) -> Settings {
    let text = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Settings::default(),
        Err(e) => {
            // ウイルス対策ソフトがつかんでいた、などで読めなかったとき。中身は壊れていないかもしれないので、
            // 写せるならファイルごと控えに写す。どちらにしても、この起動のあいだは上書きしない
            LOAD_FAILED.store(true, std::sync::atomic::Ordering::SeqCst);
            crate::util::log(&format!(
                "設定を読めませんでした。既定の値で始め、この起動のあいだは設定を保存せず、履歴の整理もしません: {e}"
            ));
            match keep_broken(path, |keep| std::fs::copy(path, keep).map(|_| ())) {
                Ok(name) => crate::util::log(&format!("元の設定のファイルを {name} に写しました")),
                Err(e2) => {
                    crate::util::log(&format!("元の設定のファイルを控えに写せませんでした: {e2}"))
                }
            }
            return Settings::default();
        }
    };
    match serde_json::from_str::<Settings>(&text) {
        Ok(s) => s.normalize(),
        Err(e) => {
            LOAD_FAILED.store(true, std::sync::atomic::Ordering::SeqCst);
            crate::util::log(&format!(
                "設定の中身を読み取れませんでした({e})。既定の値で始め、この起動のあいだは設定を保存せず、履歴の整理もしません"
            ));
            match keep_broken(path, |keep| std::fs::write(keep, &text)) {
                Ok(name) => crate::util::log(&format!("元の中身を {name} に残しました")),
                Err(e2) => crate::util::log(&format!("元の中身を控えに残せませんでした: {e2}")),
            }
            Settings::default()
        }
    }
}

/// 読めなかった設定の控えを、settings.broken.json に残す。前の控えがあるときは上書きせず、
/// settings.broken-日時.json に残す(前の控えのほうが、取り戻したい中身かもしれないため)。
/// 残したファイルの名前を返す。
fn keep_broken(
    path: &Path,
    write: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<String, String> {
    let mut keep = path.with_file_name("settings.broken.json");
    if keep.exists() {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        keep = path.with_file_name(format!("settings.broken-{stamp}.json"));
    }
    write(&keep).map_err(|e| e.to_string())?;
    Ok(keep
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default())
}

/// 設定を読めなかった起動で、保存を断るときの文。画面のトーストにそのまま出る。
const NOT_SAVED_AFTER_LOAD_FAILURE: &str = "起動したときに設定のファイル(settings.json)を読めなかったので、元の設定を守るため、この起動のあいだは設定を保存しません。アプリを起動し直してください";

/// 設定を保存する。呼ぶ側は、設定のロックを握ったまま呼ぶ(保存が重なって、片方の変更が消えないように)。
pub fn save(path: &Path, s: &Settings) -> Result<(), String> {
    save_unless_load_failed(path, s, load_failed())
}

fn save_unless_load_failed(path: &Path, s: &Settings, failed: bool) -> Result<(), String> {
    // 読めなかったのが一時的なことでも、中身が壊れていたのでも、既定の値で上書きすると
    // 除外したカテゴリーなどが消えてしまう。控えは読み込みのときに残してある
    if failed {
        return Err(NOT_SAVED_AFTER_LOAD_FAILURE.into());
    }
    let json = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    crate::util::write_atomic(path, json.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[Game]) -> Vec<&str> {
        v.iter().map(|g| g.id.as_str()).collect()
    }

    fn game(id: &str) -> Game {
        Game {
            id: id.into(),
            name: id.into(),
            added_at: 0,
        }
    }

    #[test]
    fn default_keeps_history_for_one_day() {
        let s = Settings::default();
        assert_eq!(s.retention_secs(), Some(86400));
        assert!(!s.auto_scan);
        assert_eq!(s.theme, "system");
    }

    #[test]
    fn retention_follows_days_and_forever() {
        let mut s = Settings {
            history_days: 90,
            ..Settings::default()
        };
        assert_eq!(s.retention_secs(), Some(90 * 86400));
        s.history_forever = true;
        assert_eq!(s.retention_secs(), None);
    }

    #[test]
    fn normalize_clamps_and_cleans() {
        let s = Settings {
            languages: vec![" JA ".into(), "ja".into(), "".into()],
            min_viewers: 50,
            max_viewers: 5,
            interval_min: 1,
            history_days: 0,
            theme: "pink".into(),
            include_tags: vec!["#雑談".into(), "雑談".into(), " ".into()],
            ..Settings::default()
        }
        .normalize();
        assert_eq!(s.languages, vec!["ja".to_string()]);
        assert_eq!((s.min_viewers, s.max_viewers), (5, 50));
        assert_eq!(s.interval_min, 3);
        assert_eq!(s.history_days, 1);
        assert_eq!(s.theme, "system");
        assert_eq!(s.include_tags, vec!["雑談".to_string()]);
    }

    #[test]
    fn excluded_game_leaves_followed() {
        let s = Settings {
            followed_games: vec![game("2"), game("3")],
            excluded_games: vec![game("2"), game("2")],
            ..Settings::default()
        }
        .normalize();
        assert_eq!(s.excluded_games.len(), 1);
        assert_eq!(ids(&s.followed_games), vec!["3"]);
    }

    #[test]
    fn old_fav_games_move_into_followed() {
        // 前の版(0.1.0)の settings.json。「好きなジャンル」と「フォロー中」が別々にある
        let s: Settings = serde_json::from_str(
            r#"{"fav_only": true,
                "fav_games": [{"id":"1","name":"a"},{"id":"2","name":"b"},{"id":"9","name":"x"}],
                "followed_games": [{"id":"2","name":"b"},{"id":"3","name":"c"}],
                "excluded_games": [{"id":"9","name":"x"}]}"#,
        )
        .unwrap();
        let s = s.normalize();
        // フォロー中が先、足した分が後ろ。重なり(2)は1つ、除外したもの(9)は入らない
        assert_eq!(ids(&s.followed_games), vec!["2", "3", "1"]);
        assert!(s.fav_games.is_empty());
        // 保存し直したファイルには、前の項目を書かない
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("fav_games"));
        assert!(json.contains("\"fav_only\":true"));
        // 画面から戻ってくる設定(fav_games なし)でも、そのまま読める
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(ids(&back.normalize().followed_games), vec!["2", "3", "1"]);
    }

    #[test]
    fn chinese_also_queries_hong_kong() {
        let s = Settings {
            languages: vec!["zh".into(), "ja".into()],
            ..Settings::default()
        };
        assert_eq!(
            s.query_languages(),
            vec!["zh".to_string(), "zh-hk".into(), "ja".into()]
        );
    }

    #[test]
    fn crawl_key_changes_only_with_crawl_settings() {
        let a = Settings::default();
        let mut b = a.clone();
        b.notify_new = !b.notify_new;
        b.theme = "dark".into();
        b.history_days = 30;
        assert_eq!(a.crawl_key(), b.crawl_key());
        b.max_viewers = 99;
        assert_ne!(a.crawl_key(), b.crawl_key());
    }

    #[test]
    fn following_changes_crawl_key_only_while_narrowing() {
        let off = Settings::default();
        let mut off_followed = off.clone();
        off_followed.followed_games.push(game("1"));
        assert_eq!(off.crawl_key(), off_followed.crawl_key());
        let on = Settings {
            fav_only: true,
            ..Settings::default()
        };
        let mut on_followed = on.clone();
        on_followed.followed_games.push(game("1"));
        assert_ne!(on.crawl_key(), on_followed.crawl_key());
    }

    #[test]
    fn old_settings_file_without_new_fields_still_loads() {
        // 新しい項目(history_forever, theme, auto_scan)が無い、前の版のファイル
        let s: Settings =
            serde_json::from_str(r#"{"history_days": 365, "languages": ["ja"]}"#).unwrap();
        let s = s.normalize();
        assert_eq!(s.history_days, 365);
        assert!(!s.history_forever);
        assert_eq!(s.theme, "system");
        assert_eq!(s.browser_path, "");
    }

    #[test]
    fn browser_path_is_trimmed_and_unquoted() {
        let s = Settings {
            browser_path: "  \"C:\\Program Files\\Browser\\browser.exe\"  ".into(),
            ..Settings::default()
        }
        .normalize();
        assert_eq!(s.browser_path, r"C:\Program Files\Browser\browser.exe");
    }

    #[test]
    fn broken_settings_file_is_kept_and_stops_history_cleanup() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-data")
            .join(format!("settings-broken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test dir");
        let path = dir.join("settings.json");
        std::fs::write(&path, "{ \"history_days\": 365, 壊れた").expect("write");
        let s = load(&path);
        // 既定の値(1 日)で始まるが、履歴の整理は止める。元の中身は控えに残す
        assert_eq!(s.history_days, 1);
        assert!(load_failed());
        let kept = std::fs::read_to_string(dir.join("settings.broken.json")).expect("kept copy");
        assert!(kept.contains("365"));
    }

    fn test_dir(name: &str) -> std::path::PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-data")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test dir");
        dir
    }

    #[test]
    fn unreadable_settings_file_also_counts_as_load_failure() {
        // 読み取りそのものが失敗する場合(ここではファイルの代わりにフォルダを置く)も、既定の値で始めて保存を止める
        let dir = test_dir("settings-unreadable");
        let path = dir.join("settings.json");
        std::fs::create_dir_all(&path).expect("dir in place of file");
        let s = load(&path);
        assert_eq!(s.history_days, 1);
        assert!(load_failed());
    }

    #[test]
    fn save_is_refused_after_load_failure_and_file_is_kept() {
        let dir = test_dir("settings-refuse");
        let path = dir.join("settings.json");
        std::fs::write(&path, "{\"history_days\": 365}").expect("write");
        let err = save_unless_load_failed(&path, &Settings::default(), true).unwrap_err();
        assert!(err.contains("保存しません"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"history_days\": 365}",
            "元のファイルはそのまま"
        );
        // 読めた起動では、いつもどおり保存する
        save_unless_load_failed(&path, &Settings::default(), false).expect("save");
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("\"history_days\": 1"));
    }

    #[test]
    fn earlier_broken_copy_is_not_overwritten() {
        let dir = test_dir("settings-broken-twice");
        let path = dir.join("settings.json");
        std::fs::write(dir.join("settings.broken.json"), "前の控え").expect("write");
        std::fs::write(&path, "{ 今回も壊れた 777").expect("write");
        let _ = load(&path);
        assert_eq!(
            std::fs::read_to_string(dir.join("settings.broken.json")).unwrap(),
            "前の控え"
        );
        let newer: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("settings.broken-") && n.ends_with(".json"))
            .collect();
        assert_eq!(newer.len(), 1, "{newer:?}");
        assert!(std::fs::read_to_string(dir.join(&newer[0]))
            .unwrap()
            .contains("777"));
    }
}
