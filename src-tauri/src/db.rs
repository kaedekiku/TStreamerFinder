//! 履歴 (data/history.db)。
//! - 見つけた配信者は全員、チャンネルごとに1行(配信を見かけた回数、始めた時刻・曜日の集計)。
//! - 配信1回ずつの記録(開始時刻・ジャンル・タイトル)は、♥ を付けたか一度開いた配信者だけ残す。
//!   「全体から探す」では1日に数十万件の配信が見つかるため、全員分を残すと重くなりすぎる。

use chrono::{DateTime, Datelike, Local, Timelike};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

use crate::twitch::HelixStream;

pub struct Db {
    conn: Mutex<Connection>,
}

#[derive(Serialize, Clone)]
pub struct ChannelRow {
    pub user_id: String,
    pub login: String,
    pub name: String,
    pub mark: i32,
    pub first_seen: i64,
    pub last_seen: i64,
    pub opened_count: i64,
    pub sessions: i64,
    pub last_game: String,
    /// 印(♥ / ✕)を付けた時刻。この項目ができる前に付けた印は 0(日時不明)。
    pub marked_at: i64,
    /// 利用者が残した一言のメモ(無ければ空)
    pub memo: String,
}

/// ♥ の配信者が次に配信しそうな時(1 回ずつの配信の記録から、曜日と時刻の組で数える)。
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct NextSlot {
    /// 次のその曜日・時刻の始まり(UNIX 秒)
    pub at: i64,
    /// 曜日(0=月)と時(0〜23)
    pub weekday: usize,
    pub hour: usize,
    /// その曜日・時刻に始まった配信の数と、記録のある配信の数
    pub hits: usize,
    pub total: usize,
}

/// 次に配信しそうな曜日・時刻の決め方の下限。記録がこれより少ない人には出さない。
pub const NEXT_SLOT_MIN_TOTAL: usize = 4;

/// 配信を始めた (曜日, 時) の記録から、次に配信しそうな時を選ぶ。
/// 同じ曜日・時刻に 2 回以上、かつ全体の 2 割以上が始まっている組だけを候補にし、
/// 候補のうち、今からいちばん近いものを返す。記録が少ないか、決まった曜日・時刻が無い人は None。
pub fn next_slot(starts: &[(usize, usize)], now: DateTime<Local>) -> Option<NextSlot> {
    let total = starts.len();
    if total < NEXT_SLOT_MIN_TOTAL {
        return None;
    }
    let mut counts = [[0usize; 24]; 7];
    for &(w, h) in starts {
        if w < 7 && h < 24 {
            counts[w][h] += 1;
        }
    }
    let today = now.weekday().num_days_from_monday() as i64;
    let mut best: Option<NextSlot> = None;
    for (w, row) in counts.iter().enumerate() {
        for (h, &n) in row.iter().enumerate() {
            if n < 2 || n * 5 < total {
                continue;
            }
            // 次のその曜日・その時の始まり。今その時間帯の中なら、今の時間帯を返す
            let mut days = (w as i64 - today).rem_euclid(7);
            if days == 0 && (h as u32) < now.hour() {
                days = 7;
            }
            let Some(day) = now
                .date_naive()
                .checked_add_signed(chrono::Duration::days(days))
            else {
                continue;
            };
            let Some(naive) = day.and_hms_opt(h as u32, 0, 0) else {
                continue;
            };
            let Some(at) = naive.and_local_timezone(Local).earliest() else {
                continue;
            };
            let cand = NextSlot {
                at: at.timestamp(),
                weekday: w,
                hour: h,
                hits: n,
                total,
            };
            if best.as_ref().map(|b| cand.at < b.at).unwrap_or(true) {
                best = Some(cand);
            }
        }
    }
    best
}

/// タグで探すときの候補。last_tags は直近の配信に付いていたタグ。
#[derive(Serialize, Clone)]
pub struct TagChannelRow {
    pub user_id: String,
    pub login: String,
    pub name: String,
    pub mark: i32,
    pub last_seen: i64,
    pub sessions: i64,
    pub last_game: String,
    pub last_tags: Vec<String>,
}

/// 「似ている順」の材料。♥ / ✕ を付けた配信者ごとの、ジャンル・タグ・配信を始めた時刻。
pub struct MarkProfile {
    pub mark: i32,
    /// ジャンル ID と、そのジャンルで見かけた配信の数
    pub games: HashMap<String, f64>,
    pub tags: Vec<String>,
    pub hours: Vec<i64>,
}

fn tags_json(s: &HelixStream) -> String {
    serde_json::to_string(s.tags.as_deref().unwrap_or(&[])).unwrap_or_else(|_| "[]".into())
}

#[derive(Serialize)]
pub struct SessionRow {
    pub started_at: String,
    pub first_seen: i64,
    pub last_seen: i64,
    pub peak_viewers: i64,
    pub title: String,
    pub language: String,
    pub games: String,
}

fn parse_hist(s: &str, n: usize) -> Vec<i64> {
    let mut v: Vec<i64> = s.split(',').filter_map(|x| x.trim().parse().ok()).collect();
    v.resize(n, 0);
    v
}

fn hist_str(v: &[i64]) -> String {
    v.iter()
        .map(|x| x.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

fn join_slot(day: &str, time: &str) -> String {
    if day.is_empty() {
        time.to_string()
    } else {
        format!("{day} {time}")
    }
}

/// 時刻・曜日の集計から「よく配信を始める時間帯」の短い表示を作る。
/// 履歴画面の棒グラフと同じ集計(hours/weekdays)から作るので、表示とは矛盾しない。
/// 記録が少ない(5回未満)か、曜・時ともに偏りが見えないときは None。
fn usual_slot(hours: &[i64], weekdays: &[i64]) -> Option<String> {
    let total: i64 = hours.iter().sum();
    if total < 5 {
        return None;
    }
    let pct = |n: i64| n * 100 / total;
    // 曜日: 平日(月〜金)と土日、どちらかに寄っているか
    let wd: i64 = weekdays.iter().take(5).sum();
    let we: i64 = weekdays.iter().skip(5).sum();
    let day = if pct(we) >= 60 {
        "土日"
    } else if pct(wd) >= 75 {
        "平日"
    } else {
        ""
    };
    // 時: 一番多い1時間に半分以上が集まっていれば「○時台」
    let peak = (0..24).max_by_key(|&h| hours[h])?;
    if pct(hours[peak]) >= 50 {
        return Some(join_slot(day, &format!("{peak}時台")));
    }
    // 時間帯(帯)ごとの集計で一番多い帯
    let bands: [(&str, usize, usize); 5] = [
        ("深夜", 0, 4),
        ("朝", 5, 10),
        ("昼", 11, 15),
        ("夕方", 16, 18),
        ("夜", 19, 23),
    ];
    let mut best: Option<(&str, i64)> = None;
    for (name, lo, hi) in bands {
        let s: i64 = hours[lo..=hi].iter().sum();
        if best.map(|(_, bs)| s > bs).unwrap_or(true) {
            best = Some((name, s));
        }
    }
    if let Some((name, s)) = best {
        if pct(s) >= 45 {
            return Some(join_slot(day, name));
        }
    }
    if pct(hours[peak]) >= 30 {
        return Some(join_slot(day, &format!("{peak}時台")));
    }
    if !day.is_empty() {
        return Some(format!("{day}中心"));
    }
    None
}

/// 配信開始時刻(UTC)を、この PC の時刻での (時, 曜日 0=月) にする。
pub fn local_hour_wd(started_at: &str) -> Option<(usize, usize)> {
    let t = DateTime::parse_from_rfc3339(started_at)
        .ok()?
        .with_timezone(&Local);
    Some((
        t.hour() as usize,
        t.weekday().num_days_from_monday() as usize,
    ))
}

fn has_column(c: &Connection, table: &str, col: &str) -> bool {
    let Ok(mut st) = c.prepare(&format!("PRAGMA table_info({table})")) else {
        return false;
    };
    let Ok(rows) = st.query_map([], |r| r.get::<_, String>(1)) else {
        return false;
    };
    // rows は st を借りているので、st より先に使い切る(そのまま返すと借用の順が合わない)
    #[allow(clippy::let_and_return)]
    let found = rows.flatten().any(|n| n == col);
    found
}

impl Db {
    pub fn open(path: &Path) -> Result<Db, String> {
        let conn = Connection::open(path).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS channels(
                user_id TEXT PRIMARY KEY,
                login TEXT NOT NULL,
                name TEXT NOT NULL,
                mark INTEGER NOT NULL DEFAULT 0,
                first_seen INTEGER NOT NULL,
                last_seen INTEGER NOT NULL,
                opened_count INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS sessions(
                stream_id TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                started_at TEXT NOT NULL,
                first_seen INTEGER NOT NULL,
                last_seen INTEGER NOT NULL,
                peak_viewers INTEGER NOT NULL,
                title TEXT NOT NULL,
                language TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_sessions_user ON sessions(user_id);
             CREATE INDEX IF NOT EXISTS idx_sessions_last ON sessions(last_seen);
             CREATE TABLE IF NOT EXISTS session_games(
                stream_id TEXT NOT NULL,
                game_id TEXT NOT NULL,
                game_name TEXT NOT NULL,
                PRIMARY KEY(stream_id, game_id)
             );
             CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT NOT NULL);",
        )
        .map_err(|e| e.to_string())?;
        let db = Db {
            conn: Mutex::new(conn),
        };
        db.migrate_v2()?;
        db.migrate_v3()?;
        Ok(db)
    }

    /// 版2: チャンネルの行に集計の列を足し、追わない配信者の1回ずつの記録を集計に移してから消す。
    fn migrate_v2(&self) -> Result<(), String> {
        let mut c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if has_column(&c, "channels", "sessions_seen") {
            return Ok(());
        }
        let tx = c.transaction().map_err(|e| e.to_string())?;
        tx.execute_batch(
            "ALTER TABLE channels ADD COLUMN last_stream_id TEXT NOT NULL DEFAULT '';
             ALTER TABLE channels ADD COLUMN sessions_seen INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE channels ADD COLUMN hours TEXT NOT NULL DEFAULT '';
             ALTER TABLE channels ADD COLUMN weekdays TEXT NOT NULL DEFAULT '';
             ALTER TABLE channels ADD COLUMN last_game TEXT NOT NULL DEFAULT '';",
        )
        .map_err(|e| e.to_string())?;
        // 今ある記録から集計を作る
        // (配信の数, 時刻ごとの数, 曜日ごとの数, 最後の配信 ID, 最後のカテゴリ名)
        type Agg = (i64, Vec<i64>, Vec<i64>, String, String);
        let mut agg: HashMap<String, Agg> = HashMap::new();
        {
            let mut st = tx
                .prepare(
                    "SELECT s.user_id, s.stream_id, s.started_at,
                       COALESCE((SELECT g.game_name FROM session_games g WHERE g.stream_id=s.stream_id LIMIT 1), '')
                     FROM sessions s ORDER BY s.started_at",
                )
                .map_err(|e| e.to_string())?;
            let rows = st
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for (uid, sid, started, game) in rows.flatten() {
                let e = agg
                    .entry(uid)
                    .or_insert_with(|| (0, vec![0; 24], vec![0; 7], String::new(), String::new()));
                e.0 += 1;
                if let Some((h, w)) = local_hour_wd(&started) {
                    e.1[h] += 1;
                    e.2[w] += 1;
                }
                e.3 = sid;
                e.4 = game;
            }
        }
        {
            let mut up = tx
                .prepare(
                    "UPDATE channels SET sessions_seen=?2, hours=?3, weekdays=?4, last_stream_id=?5, last_game=?6
                     WHERE user_id=?1",
                )
                .map_err(|e| e.to_string())?;
            for (uid, (n, h, w, sid, game)) in &agg {
                up.execute(params![uid, n, hist_str(h), hist_str(w), sid, game])
                    .map_err(|e| e.to_string())?;
            }
        }
        tx.execute_batch(
            "DELETE FROM session_games WHERE stream_id IN (
                SELECT s.stream_id FROM sessions s JOIN channels c ON c.user_id=s.user_id
                WHERE c.mark=0 AND c.opened_count=0);
             DELETE FROM sessions WHERE user_id IN (SELECT user_id FROM channels WHERE mark=0 AND opened_count=0);",
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        let _ = c.execute_batch("VACUUM;");
        crate::util::log("履歴の形式を新しくしました");
        Ok(())
    }

    /// 版3: 「似ている順」と、印を付けた日時の表示のための列を足す(列ごとに、無ければ足す)。
    fn migrate_v3(&self) -> Result<(), String> {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (col, def) in [
            ("last_game_id", "TEXT NOT NULL DEFAULT ''"),
            ("last_tags", "TEXT NOT NULL DEFAULT ''"),
            ("marked_at", "INTEGER NOT NULL DEFAULT 0"),
            ("memo", "TEXT NOT NULL DEFAULT ''"),
        ] {
            if !has_column(&c, "channels", col) {
                c.execute_batch(&format!("ALTER TABLE channels ADD COLUMN {col} {def};"))
                    .map_err(|e| e.to_string())?;
                crate::util::log(&format!("履歴に列 {col} を足しました"));
            }
        }
        Ok(())
    }

    pub fn meta_get(&self, k: &str) -> Option<String> {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        c.query_row("SELECT v FROM meta WHERE k=?1", [k], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    pub fn meta_set(&self, k: &str, v: &str) {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(e) = c.execute(
            "INSERT INTO meta(k,v) VALUES(?1,?2) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
            params![k, v],
        ) {
            crate::util::log(&format!("履歴に {k} を書けませんでした: {e}"));
        }
    }

    /// 1回の取得の結果を記録する。
    /// 戻り値: (初めて見たチャンネルの ID, 各チャンネルの初めて見た時刻)
    pub fn record_scan(
        &self,
        streams: &[&HelixStream],
        now: i64,
    ) -> Result<(HashSet<String>, HashMap<String, i64>), String> {
        let mut c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = c.transaction().map_err(|e| e.to_string())?;
        let mut new_ids = HashSet::new();
        let mut first_seen = HashMap::new();
        {
            let mut sel = tx
                .prepare(
                    "SELECT first_seen, last_stream_id, mark, opened_count, hours, weekdays
                     FROM channels WHERE user_id=?1",
                )
                .map_err(|e| e.to_string())?;
            let mut ins = tx
                .prepare(
                    "INSERT INTO channels(user_id,login,name,first_seen,last_seen,last_stream_id,sessions_seen,hours,weekdays,last_game,last_game_id,last_tags)
                     VALUES(?1,?2,?3,?4,?4,?5,1,?6,?7,?8,?9,?10)",
                )
                .map_err(|e| e.to_string())?;
            let mut upd_same = tx
                .prepare(
                    "UPDATE channels SET login=?2, name=?3, last_seen=?4, last_game=?5, last_game_id=?6, last_tags=?7
                     WHERE user_id=?1",
                )
                .map_err(|e| e.to_string())?;
            let mut upd_new = tx
                .prepare(
                    "UPDATE channels SET login=?2, name=?3, last_seen=?4, last_game=?5, last_stream_id=?6,
                       sessions_seen=sessions_seen+1, hours=?7, weekdays=?8, last_game_id=?9, last_tags=?10
                     WHERE user_id=?1",
                )
                .map_err(|e| e.to_string())?;
            let mut up_s = tx
                .prepare(
                    "INSERT INTO sessions(stream_id,user_id,started_at,first_seen,last_seen,peak_viewers,title,language)
                     VALUES(?1,?2,?3,?4,?4,?5,?6,?7)
                     ON CONFLICT(stream_id) DO UPDATE SET last_seen=?4,
                        peak_viewers=MAX(peak_viewers, ?5), title=?6",
                )
                .map_err(|e| e.to_string())?;
            let mut up_g = tx
                .prepare("INSERT OR IGNORE INTO session_games(stream_id,game_id,game_name) VALUES(?1,?2,?3)")
                .map_err(|e| e.to_string())?;

            for s in streams {
                let hw = local_hour_wd(&s.started_at);
                let tj = tags_json(s);
                let row = sel
                    .query_row([&s.user_id], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i32>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                        ))
                    })
                    .optional()
                    .map_err(|e| e.to_string())?;
                let tracked = match row {
                    None => {
                        let mut h = vec![0i64; 24];
                        let mut w = vec![0i64; 7];
                        if let Some((hh, ww)) = hw {
                            h[hh] += 1;
                            w[ww] += 1;
                        }
                        ins.execute(params![
                            s.user_id,
                            s.user_login,
                            s.user_name,
                            now,
                            s.id,
                            hist_str(&h),
                            hist_str(&w),
                            s.game_name,
                            s.game_id,
                            tj
                        ])
                        .map_err(|e| e.to_string())?;
                        new_ids.insert(s.user_id.clone());
                        first_seen.insert(s.user_id.clone(), now);
                        false
                    }
                    Some((fs, last_sid, mark, opened, hours, weekdays)) => {
                        first_seen.insert(s.user_id.clone(), fs);
                        if last_sid == s.id {
                            upd_same
                                .execute(params![
                                    s.user_id,
                                    s.user_login,
                                    s.user_name,
                                    now,
                                    s.game_name,
                                    s.game_id,
                                    tj
                                ])
                                .map_err(|e| e.to_string())?;
                        } else {
                            let mut h = parse_hist(&hours, 24);
                            let mut w = parse_hist(&weekdays, 7);
                            if let Some((hh, ww)) = hw {
                                h[hh] += 1;
                                w[ww] += 1;
                            }
                            upd_new
                                .execute(params![
                                    s.user_id,
                                    s.user_login,
                                    s.user_name,
                                    now,
                                    s.game_name,
                                    s.id,
                                    hist_str(&h),
                                    hist_str(&w),
                                    s.game_id,
                                    tj
                                ])
                                .map_err(|e| e.to_string())?;
                        }
                        mark != 0 || opened > 0
                    }
                };
                if tracked {
                    up_s.execute(params![
                        s.id,
                        s.user_id,
                        s.started_at,
                        now,
                        s.viewer_count,
                        s.title,
                        s.language
                    ])
                    .map_err(|e| e.to_string())?;
                    up_g.execute(params![s.id, s.game_id, s.game_name])
                        .map_err(|e| e.to_string())?;
                }
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok((new_ids, first_seen))
    }

    /// 直近の配信に指定のタグが付いていたチャンネル(新しい順)。
    /// Twitch にはタグからチャンネルを引く API が無いため、履歴が検索の入口になる。
    /// 「合わない」(mark=-1)にしたチャンネルは出さない。
    pub fn channels_by_tag(
        &self,
        tag: &str,
        name_filter: Option<&str>,
        limit: i64,
    ) -> Vec<TagChannelRow> {
        // last_tags は JSON 配列の文字列。引用符で囲んだ形で探し、部分一致の誤判定を避ける。
        // LIKE の特殊文字は打ち消す。
        let esc = tag
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
            .replace('"', "\\\"");
        let pattern = format!("%\"{esc}\"%");
        let name_pat = name_filter
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(|n| {
                format!(
                    "%{}%",
                    n.replace('\\', "\\\\")
                        .replace('%', "\\%")
                        .replace('_', "\\_")
                )
            });
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut st = match c.prepare(
            "SELECT user_id, login, name, mark, last_seen, sessions_seen, last_game, last_tags
             FROM channels
             WHERE mark >= 0 AND last_tags LIKE ?1 ESCAPE '\\'
               AND (?2 IS NULL OR name LIKE ?2 ESCAPE '\\' OR login LIKE ?2 ESCAPE '\\')
             ORDER BY last_seen DESC LIMIT ?3",
        ) {
            Ok(st) => st,
            Err(_) => return Vec::new(),
        };
        let rows = st.query_map(params![pattern, name_pat, limit.clamp(1, 500)], |r| {
            let tags_s: String = r.get(7)?;
            Ok(TagChannelRow {
                user_id: r.get(0)?,
                login: r.get(1)?,
                name: r.get(2)?,
                mark: r.get(3)?,
                last_seen: r.get(4)?,
                sessions: r.get(5)?,
                last_game: r.get(6)?,
                last_tags: serde_json::from_str(&tags_s).unwrap_or_default(),
            })
        });
        match rows {
            Ok(rows) => rows.flatten().collect(),
            Err(_) => Vec::new(),
        }
    }

    pub fn marks(&self) -> HashMap<String, i32> {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = HashMap::new();
        if let Ok(mut st) = c.prepare("SELECT user_id, mark FROM channels WHERE mark<>0") {
            if let Ok(rows) =
                st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i32>(1)?)))
            {
                for (id, m) in rows.flatten() {
                    out.insert(id, m);
                }
            }
        }
        out
    }

    /// 指定したチャンネルの (見かけた配信の数, 開いた回数)。
    pub fn channel_stats(&self, ids: &[String]) -> HashMap<String, (i64, i64)> {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = HashMap::new();
        let Ok(mut st) =
            c.prepare("SELECT sessions_seen, opened_count FROM channels WHERE user_id=?1")
        else {
            return out;
        };
        for id in ids {
            if let Ok(Some(v)) = st
                .query_row([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
                .optional()
            {
                out.insert(id.clone(), v);
            }
        }
        out
    }

    /// 指定したチャンネルの「よく配信する時間帯」の表示文(例: "平日 20時台"、"土日 昼")。
    /// 記録が少ない/偏りが無いチャンネルは結果に含まれない。
    pub fn usual_slots(&self, ids: &[String]) -> HashMap<String, String> {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = HashMap::new();
        let Ok(mut st) = c.prepare("SELECT hours, weekdays FROM channels WHERE user_id=?1") else {
            return out;
        };
        for id in ids {
            let row = st
                .query_row([id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .optional()
                .ok()
                .flatten();
            if let Some((h, w)) = row {
                if let Some(label) = usual_slot(&parse_hist(&h, 24), &parse_hist(&w, 7)) {
                    out.insert(id.clone(), label);
                }
            }
        }
        out
    }

    /// 印を付ける。日時(marked_at)は印が変わったときだけ書き換える。
    /// カードから押したときは、その配信のジャンルとタグも残す(「似ている順」の材料。
    /// ✕ の配信者は以後の取得で記録されないため、ここで残しておく)。
    #[allow(clippy::too_many_arguments)]
    pub fn set_mark(
        &self,
        user_id: &str,
        login: &str,
        name: &str,
        mark: i32,
        now: i64,
        game_id: Option<&str>,
        game_name: Option<&str>,
        tags: Option<&[String]>,
    ) -> Result<(), String> {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tj = tags.map(|t| serde_json::to_string(t).unwrap_or_else(|_| "[]".into()));
        c.execute(
            "INSERT INTO channels(user_id,login,name,mark,first_seen,last_seen,marked_at,last_game_id,last_game,last_tags)
             VALUES(?1,?2,?3,?4,?5,?5,?5,COALESCE(?6,''),COALESCE(?7,''),COALESCE(?8,''))
             ON CONFLICT(user_id) DO UPDATE SET
               marked_at=CASE WHEN mark<>?4 THEN ?5 ELSE marked_at END,
               mark=?4,
               last_game_id=COALESCE(?6,last_game_id),
               last_game=COALESCE(?7,last_game),
               last_tags=COALESCE(?8,last_tags)",
            params![user_id, login, name, mark, now, game_id, game_name, tj],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// ♥ / ✕ を付けた配信者ごとの材料(「似ている順」に使う)。
    pub fn mark_profiles(&self) -> Vec<MarkProfile> {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut by_id: HashMap<String, MarkProfile> = HashMap::new();
        if let Ok(mut st) = c.prepare(
            "SELECT user_id, mark, last_game_id, last_tags, hours FROM channels WHERE mark<>0",
        ) {
            if let Ok(rows) = st.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i32>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            }) {
                for (uid, mark, gid, tags, hours) in rows.flatten() {
                    let mut games = HashMap::new();
                    if !gid.is_empty() {
                        games.insert(gid, 1.0);
                    }
                    by_id.insert(
                        uid,
                        MarkProfile {
                            mark,
                            games,
                            tags: serde_json::from_str(&tags).unwrap_or_default(),
                            hours: parse_hist(&hours, 24),
                        },
                    );
                }
            }
        }
        // 1回ずつの記録があれば、そのジャンルも足す(見かけた回数の分だけ重くする)
        if let Ok(mut st) = c.prepare(
            "SELECT s.user_id, g.game_id, COUNT(*) FROM sessions s
               JOIN session_games g ON g.stream_id=s.stream_id
               JOIN channels c ON c.user_id=s.user_id
             WHERE c.mark<>0 AND g.game_id<>'' GROUP BY s.user_id, g.game_id",
        ) {
            if let Ok(rows) = st.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            }) {
                for (uid, gid, n) in rows.flatten() {
                    if let Some(p) = by_id.get_mut(&uid) {
                        let e = p.games.entry(gid).or_insert(0.0);
                        *e = e.max(n as f64);
                    }
                }
            }
        }
        by_id.into_values().collect()
    }

    pub fn note_opened(&self, user_id: &str) {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = c.execute(
            "UPDATE channels SET opened_count=opened_count+1 WHERE user_id=?1",
            [user_id],
        );
    }

    const CH_COLS: &'static str =
        "user_id,login,name,mark,first_seen,last_seen,opened_count,sessions_seen,last_game,marked_at,memo";

    pub fn list_marked(&self, mark: i32) -> Vec<ChannelRow> {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = vec![];
        if let Ok(mut st) = c.prepare(&format!(
            "SELECT {} FROM channels WHERE mark=?1 ORDER BY marked_at DESC, name COLLATE NOCASE",
            Self::CH_COLS
        )) {
            if let Ok(rows) = st.query_map([mark], row_to_channel) {
                out.extend(rows.flatten());
            }
        }
        out
    }

    /// (チャンネル, 時刻の集計 24, 曜日の集計 7)
    pub fn channel(&self, user_id: &str) -> Option<(ChannelRow, Vec<i64>, Vec<i64>)> {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        c.query_row(
            &format!(
                "SELECT {}, hours, weekdays FROM channels WHERE user_id=?1",
                Self::CH_COLS
            ),
            [user_id],
            |r| {
                let ch = row_to_channel(r)?;
                let h: String = r.get(11)?;
                let w: String = r.get(12)?;
                Ok((ch, parse_hist(&h, 24), parse_hist(&w, 7)))
            },
        )
        .optional()
        .ok()
        .flatten()
    }

    pub fn sessions(&self, user_id: &str, limit: i64) -> Vec<SessionRow> {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = vec![];
        if let Ok(mut st) = c.prepare(
            "SELECT s.started_at, s.first_seen, s.last_seen, s.peak_viewers, s.title, s.language,
               COALESCE((SELECT GROUP_CONCAT(NULLIF(g.game_name,''), ' / ') FROM session_games g WHERE g.stream_id=s.stream_id), '')
             FROM sessions s WHERE s.user_id=?1 ORDER BY s.started_at DESC LIMIT ?2",
        ) {
            if let Ok(rows) = st.query_map(params![user_id, limit], |r| {
                Ok(SessionRow {
                    started_at: r.get(0)?,
                    first_seen: r.get(1)?,
                    last_seen: r.get(2)?,
                    peak_viewers: r.get(3)?,
                    title: r.get(4)?,
                    language: r.get(5)?,
                    games: r.get(6)?,
                })
            }) {
                out.extend(rows.flatten());
            }
        }
        out
    }

    /// 配信者ごとのメモを残す(空にすると消える)。まだ行の無い配信者なら行を作る。
    pub fn set_memo(
        &self,
        user_id: &str,
        login: &str,
        name: &str,
        memo: &str,
        now: i64,
    ) -> Result<(), String> {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        c.execute(
            "INSERT INTO channels(user_id,login,name,first_seen,last_seen,memo)
             VALUES(?1,?2,?3,?5,?5,?4)
             ON CONFLICT(user_id) DO UPDATE SET memo=?4",
            params![user_id, login, name, memo, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// メモのある配信者の (ID → メモ)。
    pub fn memos(&self) -> HashMap<String, String> {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = HashMap::new();
        if let Ok(mut st) = c.prepare("SELECT user_id, memo FROM channels WHERE memo<>''") {
            if let Ok(rows) =
                st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            {
                out.extend(rows.flatten());
            }
        }
        out
    }

    /// ♥ の配信者ごとの、配信を始めた (曜日, 時) の記録(この PC の時刻で)。
    pub fn liked_starts(&self) -> HashMap<String, Vec<(usize, usize)>> {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        if let Ok(mut st) = c.prepare(
            "SELECT s.user_id, s.started_at FROM sessions s
               JOIN channels c ON c.user_id=s.user_id WHERE c.mark>0",
        ) {
            if let Ok(rows) =
                st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            {
                for (uid, started) in rows.flatten() {
                    if let Some((h, w)) = local_hour_wd(&started) {
                        out.entry(uid).or_default().push((w, h));
                    }
                }
            }
        }
        out
    }

    /// 古い履歴を消す。印を付けたか開いたことのあるチャンネル、メモのあるチャンネルは残す。
    /// 1回ずつの記録も、♥・✕ の印があるか開いたことのあるチャンネルの分は消さない
    /// (チャンネルの行と同じ扱いにする)。
    pub fn prune(&self, keep_secs: i64, now: i64) {
        let cutoff = now - keep_secs;
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(e) = c.execute_batch(&format!(
            "DELETE FROM session_games WHERE stream_id IN (
                SELECT s.stream_id FROM sessions s
                WHERE s.last_seen < {cutoff}
                  AND NOT EXISTS (SELECT 1 FROM channels c WHERE c.user_id = s.user_id AND (c.mark <> 0 OR c.opened_count > 0 OR c.memo <> '')));
             DELETE FROM sessions WHERE last_seen < {cutoff}
               AND NOT EXISTS (SELECT 1 FROM channels c WHERE c.user_id = sessions.user_id AND (c.mark <> 0 OR c.opened_count > 0 OR c.memo <> ''));
             DELETE FROM channels WHERE last_seen < {cutoff} AND mark = 0 AND opened_count = 0 AND memo = '';
             PRAGMA wal_checkpoint(TRUNCATE);"
        )) {
            crate::util::log(&format!("古い履歴を消せませんでした: {e}"));
        }
    }

    /// 履歴の控えを1つのファイルに書き出す(VACUUM INTO)。書き出し先はまだ無いファイルにすること。
    pub fn backup_to(&self, path: &Path) -> Result<(), String> {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        c.execute("VACUUM INTO ?1", [path.to_string_lossy().as_ref()])
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn counts(&self) -> (i64, i64) {
        let c = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ch = c
            .query_row("SELECT COUNT(*) FROM channels", [], |r| r.get(0))
            .unwrap_or(0);
        let se = c
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
            .unwrap_or(0);
        (ch, se)
    }
}

fn row_to_channel(r: &rusqlite::Row) -> rusqlite::Result<ChannelRow> {
    Ok(ChannelRow {
        user_id: r.get(0)?,
        login: r.get(1)?,
        name: r.get(2)?,
        mark: r.get(3)?,
        first_seen: r.get(4)?,
        last_seen: r.get(5)?,
        opened_count: r.get(6)?,
        sessions: r.get(7)?,
        last_game: r.get(8)?,
        marked_at: r.get(9)?,
        memo: r.get(10)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(user: &str, stream_id: &str) -> HelixStream {
        HelixStream {
            id: stream_id.into(),
            user_id: user.into(),
            user_login: format!("login_{user}"),
            user_name: format!("name_{user}"),
            game_id: "509658".into(),
            game_name: "Just Chatting".into(),
            title: "test".into(),
            tags: Some(vec!["日本語".into()]),
            viewer_count: 3,
            started_at: "2026-12-01T10:00:00Z".into(),
            language: "ja".into(),
            thumbnail_url: String::new(),
        }
    }

    fn db_with(users: &[&str], at: i64) -> Db {
        let db = Db::open(Path::new(":memory:")).expect("open");
        let streams: Vec<HelixStream> =
            users.iter().map(|u| stream(u, &format!("s_{u}"))).collect();
        let refs: Vec<&HelixStream> = streams.iter().collect();
        db.record_scan(&refs, at).expect("record");
        db
    }

    #[test]
    fn memo_is_saved_kept_by_prune_and_cleared_when_empty() {
        let db = db_with(&["1", "2"], 1000);
        db.set_memo("1", "login_1", "name_1", "歌がうまい", 1000)
            .expect("memo");
        // まだ行の無い配信者にもメモを残せる
        db.set_memo("9", "login_9", "name_9", "コラボ相手", 1000)
            .expect("memo");
        let m = db.memos();
        assert_eq!(m.get("1").map(String::as_str), Some("歌がうまい"));
        assert_eq!(m.get("9").map(String::as_str), Some("コラボ相手"));
        assert!(!m.contains_key("2"));
        // 古い履歴を消しても、メモのある配信者は残る
        db.prune(10, 100_000);
        let (ch, _, _) = db.channel("1").expect("kept");
        assert_eq!(ch.memo, "歌がうまい");
        assert!(db.channel("2").is_none());
        db.set_memo("1", "login_1", "name_1", "", 2000)
            .expect("clear");
        assert!(!db.memos().contains_key("1"));
    }

    fn local(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Local> {
        chrono::NaiveDate::from_ymd_opt(y, mo, d)
            .unwrap()
            .and_hms_opt(h, mi, 0)
            .unwrap()
            .and_local_timezone(Local)
            .earliest()
            .unwrap()
    }

    #[test]
    fn next_slot_needs_enough_records_and_a_repeated_slot() {
        // 2026-12-19 は土曜(5)
        let now = local(2026, 12, 19, 12, 0);
        // 記録が少ない人には出さない
        assert!(next_slot(&[(5, 21), (5, 21), (5, 21)], now).is_none());
        // 毎回ばらばらの人にも出さない
        assert!(next_slot(&[(0, 1), (1, 2), (2, 3), (3, 4), (4, 5)], now).is_none());
    }

    #[test]
    fn next_slot_picks_the_nearest_usual_slot() {
        let now = local(2026, 12, 19, 12, 0); // 土曜 12:00
                                              // 土曜 21 時が 3 回、水曜 20 時が 3 回、その他 2 回
        let starts = [
            (5, 21),
            (5, 21),
            (5, 21),
            (2, 20),
            (2, 20),
            (2, 20),
            (0, 9),
            (1, 9),
        ];
        let n = next_slot(&starts, now).expect("slot");
        assert_eq!((n.weekday, n.hour, n.hits, n.total), (5, 21, 3, 8));
        assert_eq!(n.at, local(2026, 12, 19, 21, 0).timestamp());
        // 土曜 22 時なら、今日の 21 時は過ぎたので、次は水曜 20 時
        let n = next_slot(&starts, local(2026, 12, 19, 22, 0)).expect("slot");
        assert_eq!((n.weekday, n.hour), (2, 20));
        assert_eq!(n.at, local(2026, 12, 23, 20, 0).timestamp());
        // 土曜 21:30 は、その時間帯の中なので今日の 21 時
        let n = next_slot(&starts, local(2026, 12, 19, 21, 30)).expect("slot");
        assert_eq!(n.at, local(2026, 12, 19, 21, 0).timestamp());
    }

    #[test]
    fn first_scan_reports_everyone_as_new_and_second_scan_nobody() {
        let db = Db::open(Path::new(":memory:")).expect("open");
        let a = stream("1", "s1");
        let (new_ids, _) = db.record_scan(&[&a], 1000).expect("record");
        assert!(new_ids.contains("1"));
        let (new_ids, _) = db.record_scan(&[&a], 2000).expect("record");
        assert!(new_ids.is_empty());
    }

    #[test]
    fn prune_removes_old_unmarked_channels_and_keeps_marked_ones() {
        let day = 86400;
        let db = db_with(&["old", "liked", "hidden"], 1000);
        db.set_mark(
            "liked",
            "login_liked",
            "name_liked",
            1,
            1000,
            None,
            None,
            None,
        )
        .expect("mark");
        db.set_mark(
            "hidden",
            "login_hidden",
            "name_hidden",
            -1,
            1000,
            None,
            None,
            None,
        )
        .expect("mark");
        // 対照: 期限の内側では、誰も消えない
        db.prune(day, 1000 + day - 1);
        assert_eq!(db.counts().0, 3);
        // 期限を過ぎると、印の無いチャンネルだけが消える
        db.prune(day, 1000 + day + 1);
        assert_eq!(db.counts().0, 2);
        let marks = db.marks();
        assert_eq!(marks.get("liked"), Some(&1));
        assert_eq!(marks.get("hidden"), Some(&-1));
        assert!(db.channel("old").is_none());
    }

    #[test]
    fn prune_keeps_recently_seen_channels() {
        let db = db_with(&["a"], 1000);
        let a = stream("a", "s_a2");
        db.record_scan(&[&a], 200_000).expect("record");
        db.prune(86400, 200_100);
        assert_eq!(db.counts().0, 1);
    }

    #[test]
    fn pruned_channel_is_new_again_when_seen_later() {
        let db = db_with(&["a"], 1000);
        db.prune(86400, 1000 + 86400 + 1);
        let a = stream("a", "s_a3");
        let (new_ids, _) = db.record_scan(&[&a], 300_000).expect("record");
        assert!(new_ids.contains("a"));
    }

    #[test]
    fn marked_at_changes_only_when_mark_changes() {
        let db = db_with(&["a"], 1000);
        db.set_mark("a", "login_a", "name_a", -1, 5000, None, None, None)
            .expect("mark");
        db.set_mark("a", "login_a", "name_a", -1, 9000, None, None, None)
            .expect("mark");
        let rows = db.list_marked(-1);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].marked_at, 5000);
    }
}
