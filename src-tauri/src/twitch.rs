//! Twitch の公式 API (Helix) と認証 (id.twitch.tv) を呼ぶ部分。
//! トークンと Client Secret はこのファイルの外へ出さない。画面にもログにも出さない。
//!
//! 使い方は 2 つあり、同時には使わない。
//! - ログインして使う: data/client_secret.txt が無いとき。デバイスコード方式でログインし、token.json を使う。
//! - ログインなしで使う: data/client_secret.txt が有るとき。アプリ用のトークン(client credentials)を使う。
//!   このあいだは token.json を読まず、確かめず、更新せず、消さない(ログインの情報を壊さないため)。

use crate::util::{log, now, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

pub const NOT_LOGGED_IN: &str = "NOT_LOGGED_IN";
const SCOPES: &str = "user:read:follows";
const HELIX: &str = "https://api.twitch.tv/helix/";
const ID: &str = "https://id.twitch.tv/oauth2/";

#[derive(Clone, Serialize, Deserialize)]
pub struct Token {
    access_token: String,
    refresh_token: String,
    expires_at: i64,
    pub user_id: String,
    pub login: String,
}

#[derive(Default, Clone, Serialize)]
pub struct RateInfo {
    pub limit: Option<i64>,
    pub remaining: Option<i64>,
    pub reset: Option<i64>,
}

#[derive(Clone, Serialize)]
pub struct DeviceStart {
    #[serde(skip)]
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub interval: u64,
    pub expires_in: u64,
}

#[derive(Deserialize, Serialize, Clone, Default, Debug)]
#[serde(default)]
pub struct HelixStream {
    pub id: String,
    pub user_id: String,
    pub user_login: String,
    pub user_name: String,
    pub game_id: String,
    pub game_name: String,
    pub title: String,
    pub tags: Option<Vec<String>>,
    pub viewer_count: u32,
    pub started_at: String,
    pub language: String,
    pub thumbnail_url: String,
}

/// Helix の配信の一覧(`data` の配列)を 1 件ずつ読む。読めなかった件数も返す。
/// 前は配列ごと読んでいたので、1 件でも型に合わない値(null など)があるとページ全体が空になり、
/// そのページを最後のページと見なして、取得が途中で終わっていた。
pub fn parse_streams(data: &serde_json::Value) -> (Vec<HelixStream>, usize) {
    let mut ok = vec![];
    let mut bad = 0;
    for item in data.as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        match serde_json::from_value::<HelixStream>(item.clone()) {
            Ok(st) => ok.push(st),
            Err(_) => bad += 1,
        }
    }
    (ok, bad)
}

/// data/client_secret.txt の状態。中身を表示や記録に出さないよう、Debug も Serialize も付けない。
enum SecretFile {
    /// ファイルが無い(ログインして使う)
    Absent,
    /// ファイルは有るが、読めないか、中身が Client Secret の形をしていない
    Bad,
    Present(String),
}

pub struct Twitch {
    http: reqwest::Client,
    token_path: PathBuf,
    client_id: Option<String>,
    secret: SecretFile,
    /// ログインなしで使うときの、アプリ用のトークン。ファイルには残さず、起動のたびに取り直す。
    app_token: tokio::sync::Mutex<Option<String>>,
    /// 呼び先。試験のときだけ、手元の偽のサーバーに向ける(設定や環境変数では変えられない)。
    id_base: String,
    helix_base: String,
    token: tokio::sync::Mutex<Option<Token>>,
    rate: std::sync::Mutex<RateInfo>,
    /// 本人の操作ではなくログインが切れた(更新できずにトークンを捨てた)ときに立てる。
    /// 取得のループが一度だけ読み取って、通知を出す。
    lost: std::sync::atomic::AtomicBool,
}

fn body_message(v: &Value) -> String {
    v.get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string()
}

/// client_id.txt や client_secret.txt の中身から、前後の空白と BOM を取る。英数字だけでなければ None。
fn clean_key(text: &str) -> Option<String> {
    let s = text.trim().trim_start_matches('\u{feff}').trim();
    (!s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric())).then(|| s.to_string())
}

impl Twitch {
    pub fn new(data_dir: &std::path::Path) -> Self {
        Self::build(data_dir, ID, HELIX)
    }

    fn build(data_dir: &std::path::Path, id_base: &str, helix_base: &str) -> Self {
        let client_id = std::fs::read_to_string(data_dir.join("client_id.txt"))
            .ok()
            .and_then(|s| clean_key(&s));
        let secret = match std::fs::read_to_string(data_dir.join("client_secret.txt")) {
            Ok(text) => match clean_key(&text) {
                Some(s) => SecretFile::Present(s),
                None => {
                    log("client_secret.txt の中身が Client Secret の形ではありません(英数字だけを書いてください)");
                    SecretFile::Bad
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => SecretFile::Absent,
            Err(e) => {
                log(&format!("client_secret.txt を読めませんでした: {e}"));
                SecretFile::Bad
            }
        };
        let token_path = data_dir.join("token.json");
        // ログインなしで使うあいだは、token.json に触れない(読みもしない)
        let token = if matches!(secret, SecretFile::Absent) {
            std::fs::read_to_string(&token_path)
                .ok()
                .and_then(|s| serde_json::from_str::<Token>(&s).ok())
        } else {
            log("client_secret.txt があるので、ログインなしで使います");
            None
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("TStreamerFinder/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|e| {
                log(&format!(
                    "通信の準備に失敗しました(既定の設定で続けます): {e}"
                ));
                reqwest::Client::new()
            });
        Twitch {
            http,
            token_path,
            client_id,
            secret,
            app_token: tokio::sync::Mutex::new(None),
            id_base: id_base.to_string(),
            helix_base: helix_base.to_string(),
            token: tokio::sync::Mutex::new(token),
            rate: std::sync::Mutex::new(RateInfo::default()),
            lost: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn has_client_id(&self) -> bool {
        self.client_id.is_some()
    }

    /// ログインなしで使っているか(data/client_secret.txt が有るか)。
    pub fn no_login(&self) -> bool {
        !matches!(self.secret, SecretFile::Absent)
    }

    fn cid(&self) -> Result<&str, String> {
        self.client_id
            .as_deref()
            .ok_or_else(|| "client_id.txt がありません".to_string())
    }

    pub async fn user(&self) -> Option<(String, String)> {
        self.token
            .lock()
            .await
            .as_ref()
            .map(|t| (t.user_id.clone(), t.login.clone()))
    }

    pub fn rate(&self) -> RateInfo {
        self.rate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn save_token(&self, t: &Token) {
        match serde_json::to_vec(t) {
            Ok(b) => {
                if let Err(e) = write_atomic(&self.token_path, &b) {
                    log(&format!("トークンの保存に失敗: {e}"));
                }
            }
            Err(e) => log(&format!("トークンの保存に失敗: {e}")),
        }
    }

    /// ログインが切れたかを読み、読んだら戻す(通知を一度だけにするため)。
    pub fn take_lost(&self) -> bool {
        self.lost.swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    fn mark_lost(&self) {
        self.lost.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn delete_token_file(&self) {
        // ログインなしで使うあいだは、ログインの情報を消さない
        if self.no_login() {
            return;
        }
        let _ = std::fs::remove_file(&self.token_path);
    }

    // ---------------- ログインなし(アプリ用のトークン) ----------------

    /// アプリ用のトークン。まだ無ければ Twitch から取る。
    async fn app_access(&self) -> Result<String, String> {
        let mut guard = self.app_token.lock().await;
        if let Some(t) = guard.as_ref() {
            return Ok(t.clone());
        }
        let t = self.request_app_token().await?;
        *guard = Some(t.clone());
        Ok(t)
    }

    /// 使えなくなったアプリ用のトークンを捨てる(次に使うときに取り直す)。
    async fn drop_app_token(&self, stale: &str) {
        let mut guard = self.app_token.lock().await;
        if guard.as_deref() == Some(stale) {
            *guard = None;
        }
    }

    /// client credentials 方式でアプリ用のトークンを取る。Client Secret は送信の本文にだけ入れ、
    /// エラーの文にも記録にも入れない。
    async fn request_app_token(&self) -> Result<String, String> {
        let cid = self.cid()?;
        let SecretFile::Present(secret) = &self.secret else {
            return Err("client_secret.txt の中身を読み取れません。Client Secret だけを書いて保存し、アプリを起動し直してください。".into());
        };
        let resp = self
            .http
            .post(format!("{}token", self.id_base))
            .form(&[
                ("client_id", cid),
                ("client_secret", secret.as_str()),
                ("grant_type", "client_credentials"),
            ])
            .send()
            .await
            .map_err(|e| format!("通信エラー: {}", e.without_url()))?;
        let status = resp.status().as_u16();
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        let access = v["access_token"].as_str().unwrap_or("");
        if status == 200 && !access.is_empty() {
            log("ログインなしで使うためのトークンを取りました");
            return Ok(access.to_string());
        }
        if (400..500).contains(&status) {
            return Err(format!(
                "ログインなしで使うためのトークンを取れませんでした ({status})。client_id.txt と client_secret.txt が、同じアプリのものかを確かめてください。"
            ));
        }
        Err(format!("トークンの取得でエラー ({status})"))
    }

    /// 起動時と1時間ごとに、アプリ用のトークンがまだ使えるかを確かめる。使えなければ捨てる。
    async fn validate_app(&self) {
        let Some(access) = self.app_token.lock().await.clone() else {
            return;
        };
        match self.validate_raw(&access).await {
            Ok(Some(_)) => {}
            Ok(None) => self.drop_app_token(&access).await,
            Err(e) => log(&e),
        }
    }

    // ---------------- 認証 ----------------

    /// デバイスコード方式の開始。ユーザーは表示されたコードを Twitch のページで入力する。
    pub async fn start_device(&self) -> Result<DeviceStart, String> {
        if self.no_login() {
            return Err("ログインなしで使っているあいだは、ログインできません。ログインして使うときは、アプリを終了して client_secret.txt を data フォルダから出してください。".into());
        }
        let cid = self.cid()?;
        let resp = self
            .http
            .post(format!("{}device", self.id_base))
            .form(&[("client_id", cid), ("scopes", SCOPES)])
            .send()
            .await
            .map_err(|e| format!("通信エラー: {}", e.without_url()))?;
        let status = resp.status().as_u16();
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        if status != 200 {
            return Err(format!(
                "ログインを始められませんでした ({status} {})。Client ID と、アプリのタイプが「公開」になっているかを確かめてください。",
                body_message(&v)
            ));
        }
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let n = |k: &str, d: u64| v.get(k).and_then(|x| x.as_u64()).unwrap_or(d);
        Ok(DeviceStart {
            device_code: s("device_code"),
            user_code: s("user_code"),
            verification_uri: s("verification_uri"),
            interval: n("interval", 5).max(1),
            expires_in: n("expires_in", 1800),
        })
    }

    /// ユーザーが承認するまで待つ。
    pub async fn poll_device(&self, ds: &DeviceStart) -> Result<(), String> {
        let cid = self.cid()?.to_string();
        let deadline = now() + ds.expires_in as i64;
        let mut interval = ds.interval;
        while now() < deadline {
            tokio::time::sleep(Duration::from_secs(interval)).await;
            let resp = self
                .http
                .post(format!("{}token", self.id_base))
                .form(&[
                    ("client_id", cid.as_str()),
                    ("scopes", SCOPES),
                    ("device_code", ds.device_code.as_str()),
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ])
                .send()
                .await;
            let resp = match resp {
                Ok(r) => r,
                Err(_) => continue,
            };
            let status = resp.status().as_u16();
            let v: Value = resp.json().await.unwrap_or(Value::Null);
            if status == 200 {
                let access = v["access_token"].as_str().unwrap_or("").to_string();
                let refresh = v["refresh_token"].as_str().unwrap_or("").to_string();
                let exp = v["expires_in"].as_i64().unwrap_or(14400);
                let (user_id, login) = self
                    .validate_raw(&access)
                    .await?
                    .ok_or_else(|| "ログイン直後の確認に失敗しました".to_string())?;
                let t = Token {
                    access_token: access,
                    refresh_token: refresh,
                    expires_at: now() + exp,
                    user_id,
                    login,
                };
                self.save_token(&t);
                *self.token.lock().await = Some(t);
                // 静かにする時間のあいだに残っていた「ログインが切れました」の印は、もう要らない
                self.lost.store(false, std::sync::atomic::Ordering::SeqCst);
                log("ログインしました");
                return Ok(());
            }
            let msg = body_message(&v);
            match msg.as_str() {
                "authorization_pending" => {}
                "slow_down" => interval += 5,
                _ => return Err(format!("ログインできませんでした ({status} {msg})")),
            }
        }
        Err("ログインの待ち時間が過ぎました。もう一度お試しください。".into())
    }

    /// /validate を呼ぶ。Some((user_id, login)) = 有効、None = 無効。
    async fn validate_raw(&self, access: &str) -> Result<Option<(String, String)>, String> {
        let resp = self
            .http
            .get(format!("{}validate", self.id_base))
            .header("Authorization", format!("OAuth {access}"))
            .send()
            .await
            .map_err(|e| format!("通信エラー: {}", e.without_url()))?;
        match resp.status().as_u16() {
            200 => {
                let v: Value = resp.json().await.unwrap_or(Value::Null);
                Ok(Some((
                    v["user_id"].as_str().unwrap_or("").to_string(),
                    v["login"].as_str().unwrap_or("").to_string(),
                )))
            }
            401 => Ok(None),
            s => Err(format!("トークンの確認でエラー ({s})")),
        }
    }

    /// 起動時と1時間ごとに呼ぶ(Twitch の決まり)。戻り値: ログインしているか。
    pub async fn validate(&self) -> bool {
        if self.no_login() {
            self.validate_app().await;
            return false;
        }
        let access = match self.token.lock().await.as_ref() {
            Some(t) => t.access_token.clone(),
            None => return false,
        };
        match self.validate_raw(&access).await {
            Ok(Some(_)) => true,
            Ok(None) => self.refresh(&access).await.is_ok(),
            Err(e) => {
                log(&e);
                true // 通信できないだけなら、ログイン状態は保つ
            }
        }
    }

    /// トークンを更新する。リフレッシュトークンは1回しか使えないので、ロックの中で行い、すぐ保存する。
    async fn refresh(&self, stale_access: &str) -> Result<(), String> {
        if self.no_login() {
            return Err(NOT_LOGGED_IN.into());
        }
        let cid = self.cid()?.to_string();
        let mut guard = self.token.lock().await;
        let Some(cur) = guard.clone() else {
            return Err(NOT_LOGGED_IN.into());
        };
        if cur.access_token != stale_access {
            return Ok(()); // 他の処理がもう更新した
        }
        let resp = self
            .http
            .post(format!("{}token", self.id_base))
            .form(&[
                ("client_id", cid.as_str()),
                ("grant_type", "refresh_token"),
                ("refresh_token", cur.refresh_token.as_str()),
            ])
            .send()
            .await
            .map_err(|e| format!("通信エラー: {}", e.without_url()))?;
        let status = resp.status().as_u16();
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        if status == 200 {
            let t = Token {
                access_token: v["access_token"].as_str().unwrap_or("").to_string(),
                refresh_token: v["refresh_token"]
                    .as_str()
                    .map(|s| s.to_string())
                    .unwrap_or(cur.refresh_token.clone()),
                expires_at: now() + v["expires_in"].as_i64().unwrap_or(14400),
                user_id: cur.user_id.clone(),
                login: cur.login.clone(),
            };
            self.save_token(&t);
            *guard = Some(t);
            log("トークンを更新しました");
            Ok(())
        } else if status == 400 || status == 401 {
            log(&format!(
                "トークンを更新できませんでした ({status})。ログインし直しが必要です"
            ));
            *guard = None;
            self.delete_token_file();
            self.mark_lost();
            Err(NOT_LOGGED_IN.into())
        } else {
            Err(format!("トークンの更新でエラー ({status})"))
        }
    }

    pub async fn logout(&self) {
        // ログインなしで使うあいだは、何もしない(ログインの情報に触れない)
        if self.no_login() {
            return;
        }
        let t = self.token.lock().await.take();
        self.delete_token_file();
        if let (Some(t), Ok(cid)) = (t, self.cid()) {
            let _ = self
                .http
                .post(format!("{}revoke", self.id_base))
                .form(&[("client_id", cid), ("token", t.access_token.as_str())])
                .send()
                .await;
        }
        log("ログアウトしました");
    }

    // ---------------- Helix ----------------

    fn update_rate(&self, h: &reqwest::header::HeaderMap) {
        let g = |k: &str| {
            h.get(k)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<i64>().ok())
        };
        let mut r = self
            .rate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(v) = g("ratelimit-limit") {
            r.limit = Some(v);
        }
        if let Some(v) = g("ratelimit-remaining") {
            r.remaining = Some(v);
        }
        if let Some(v) = g("ratelimit-reset") {
            r.reset = Some(v);
        }
    }

    /// 残りの回数が少なければ、回復するまで待つ。上限の数は決め打ちせず、返ってきたヘッダーに従う。
    async fn pace(&self) {
        let wait = {
            let r = self
                .rate
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match (r.remaining, r.reset, r.limit) {
                (Some(rem), Some(reset), lim) => {
                    let reserve = lim.map(|l| (l / 20).max(5)).unwrap_or(20);
                    if rem <= reserve && reset > now() {
                        (reset - now() + 1).min(65)
                    } else {
                        0
                    }
                }
                _ => 0,
            }
        };
        if wait > 0 {
            tokio::time::sleep(Duration::from_secs(wait as u64)).await;
        }
    }

    pub async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value, String> {
        let cid = self.cid()?.to_string();
        let app_mode = self.no_login();
        let mut refreshed = false;
        // 通信エラーと 5xx は、待ち時間を延ばしながら 2 回までやり直す
        // (一瞬の切断や Twitch 側の一時的な不調で、その回の取得を丸ごと捨てないように)
        let mut retries_transient: u64 = 0;
        let mut retries_429 = 0;
        loop {
            let access = if app_mode {
                self.app_access().await?
            } else {
                match self.token.lock().await.as_ref() {
                    Some(t) => t.access_token.clone(),
                    None => return Err(NOT_LOGGED_IN.into()),
                }
            };
            self.pace().await;
            let resp = match self
                .http
                .get(format!("{}{path}", self.helix_base))
                .query(query)
                .header("Client-Id", &cid)
                .bearer_auth(&access)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) if retries_transient < 2 => {
                    retries_transient += 1;
                    let wait = 2 * retries_transient;
                    log(&format!(
                        "通信エラーのため {wait} 秒後にやり直します ({path}): {}",
                        e.without_url()
                    ));
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    continue;
                }
                Err(e) => return Err(format!("通信エラー: {}", e.without_url())),
            };
            self.update_rate(resp.headers());
            let status = resp.status().as_u16();
            match status {
                200 => {
                    return resp
                        .json::<Value>()
                        .await
                        .map_err(|e| format!("応答を読めませんでした: {}", e.without_url()))
                }
                // ログインなし: トークンを 1 回だけ取り直す。それでも断られたら、やめる
                401 if app_mode && !refreshed => {
                    refreshed = true;
                    self.drop_app_token(&access).await;
                }
                401 if app_mode => {
                    self.drop_app_token(&access).await;
                    return Err("Twitch がトークンを受け付けませんでした (401)。client_id.txt と client_secret.txt を確かめてください。".into());
                }
                401 if !refreshed => {
                    refreshed = true;
                    self.refresh(&access).await?;
                }
                401 => {
                    *self.token.lock().await = None;
                    self.delete_token_file();
                    self.mark_lost();
                    return Err(NOT_LOGGED_IN.into());
                }
                429 if retries_429 < 5 => {
                    retries_429 += 1;
                    let reset = self
                        .rate
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .reset
                        .unwrap_or(now() + 5);
                    let wait = (reset - now() + 1).clamp(1, 65);
                    log(&format!("呼べる回数の上限に達したので {wait} 秒待ちます"));
                    tokio::time::sleep(Duration::from_secs(wait as u64)).await;
                }
                500..=599 if retries_transient < 2 => {
                    retries_transient += 1;
                    let wait = 2 * retries_transient;
                    log(&format!(
                        "Twitch API エラー {status} ({path}) のため {wait} 秒後にやり直します"
                    ));
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                }
                _ => {
                    let v: Value = resp.json().await.unwrap_or(Value::Null);
                    return Err(format!(
                        "Twitch API エラー {status} ({path}): {}",
                        body_message(&v)
                    ));
                }
            }
        }
    }

    /// フォロー中のチャンネルの ID。
    pub async fn followed_ids(&self) -> Result<HashSet<String>, String> {
        let (uid, _) = self.user().await.ok_or(NOT_LOGGED_IN)?;
        let mut out = HashSet::new();
        let mut after: Option<String> = None;
        for _ in 0..200 {
            let mut q = vec![("user_id", uid.clone()), ("first", "100".to_string())];
            if let Some(a) = &after {
                q.push(("after", a.clone()));
            }
            let v = self.get("channels/followed", &q).await?;
            if let Some(arr) = v["data"].as_array() {
                for c in arr {
                    if let Some(id) = c["broadcaster_id"].as_str() {
                        out.insert(id.to_string());
                    }
                }
            }
            after = v["pagination"]["cursor"].as_str().map(|s| s.to_string());
            if after.is_none() {
                break;
            }
        }
        Ok(out)
    }

    /// フォロー中のチャンネルのうち、いま配信中のもの(多くても 300 件)。
    pub async fn followed_live(&self) -> Result<Vec<HelixStream>, String> {
        let (uid, _) = self.user().await.ok_or(NOT_LOGGED_IN)?;
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..3 {
            let mut q = vec![("user_id", uid.clone()), ("first", "100".to_string())];
            if let Some(a) = &after {
                q.push(("after", a.clone()));
            }
            let v = self.get("streams/followed", &q).await?;
            let (data, _) = parse_streams(&v["data"]);
            out.extend(data);
            after = v["pagination"]["cursor"].as_str().map(|s| s.to_string());
            if after.is_none() {
                break;
            }
        }
        Ok(out)
    }

    /// 自分の配信(配信していなければ None)。
    pub async fn own_stream(&self) -> Result<Option<HelixStream>, String> {
        let (uid, _) = self.user().await.ok_or(NOT_LOGGED_IN)?;
        let v = self.get("streams", &[("user_id", uid)]).await?;
        let (data, _) = parse_streams(&v["data"]);
        Ok(data.into_iter().next())
    }

    pub async fn search_categories(&self, query: &str) -> Result<Value, String> {
        let v = self
            .get(
                "search/categories",
                &[("query", query.to_string()), ("first", "30".to_string())],
            )
            .await?;
        Ok(v["data"].clone())
    }

    /// 人気のカテゴリ。返る順番がそのまま視聴者数の多い順。
    pub async fn top_games(&self) -> Result<Value, String> {
        let v = self
            .get("games/top", &[("first", "100".to_string())])
            .await?;
        Ok(v["data"].clone())
    }

    /// 名前でチャンネルを探す。live_only=false なので、配信していないチャンネルも返る。
    /// ただし照合はログイン名・表示名の前方一致だけ(タグでは引けない)。
    pub async fn search_channels(&self, query: &str, first: u32) -> Result<Value, String> {
        let v = self
            .get(
                "search/channels",
                &[
                    ("query", query.to_string()),
                    ("live_only", "false".to_string()),
                    ("first", first.clamp(1, 100).to_string()),
                ],
            )
            .await?;
        Ok(v["data"].clone())
    }

    /// ビデオ(アーカイブ等)の一覧。id / user_id / game_id のどれか1つが要る。
    /// 応答全体(data と pagination)をそのまま返す。
    pub async fn videos(&self, query: &[(&str, String)]) -> Result<Value, String> {
        self.get("videos", query).await
    }

    /// ID を100件ずつに分けて呼び、data をつないで返す。param は繰り返し指定できる名前。
    async fn get_by_ids(
        &self,
        path: &str,
        param: &str,
        ids: &[String],
    ) -> Result<Vec<Value>, String> {
        let mut out = Vec::new();
        for chunk in ids.chunks(100) {
            let q: Vec<(&str, String)> = chunk.iter().map(|id| (param, id.clone())).collect();
            let v = self.get(path, &q).await?;
            if let Some(arr) = v["data"].as_array() {
                out.extend(arr.iter().cloned());
            }
        }
        Ok(out)
    }

    /// チャンネルの現在の設定(タグ・言語・カテゴリ)。配信していなくても取れる。
    pub async fn channels_by_ids(&self, ids: &[String]) -> Result<Vec<Value>, String> {
        self.get_by_ids("channels", "broadcaster_id", ids).await
    }

    /// 指定したチャンネルのうち、今配信しているものだけが返る。
    pub async fn streams_by_ids(&self, ids: &[String]) -> Result<Vec<Value>, String> {
        self.get_by_ids("streams", "user_id", ids).await
    }

    /// ユーザーの基本情報(プロフィール画像など)。
    pub async fn users_by_ids(&self, ids: &[String]) -> Result<Vec<Value>, String> {
        self.get_by_ids("users", "id", ids).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    /// 偽のサーバーが受け取った 1 回の呼び出し
    #[derive(Clone)]
    struct Seen {
        method: String,
        path: String,
        auth: String,
        body: String,
    }

    /// 手元だけで動く、最小の HTTP サーバー。受け取った呼び出しを覚え、reply の返す (状態, 本文) を返す。
    fn mock_server(
        reply: impl Fn(&Seen, usize) -> (u16, String) + Send + 'static,
    ) -> (String, Arc<Mutex<Vec<Seen>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}/", listener.local_addr().expect("addr"));
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::new(Mutex::new(vec![]));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, body) = loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break (String::from_utf8_lossy(&buf).to_string(), String::new());
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(i) = text.find("\r\n\r\n") {
                        let head = text[..i].to_string();
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if buf.len() >= i + 4 + len {
                            break (head, text[i + 4..].to_string());
                        }
                    }
                };
                let first = head.lines().next().unwrap_or("").to_string();
                let mut parts = first.split(' ');
                let one = Seen {
                    method: parts.next().unwrap_or("").to_string(),
                    path: parts.next().unwrap_or("").to_string(),
                    auth: head
                        .lines()
                        .find(|l| l.to_lowercase().starts_with("authorization:"))
                        .map(|l| l[14..].trim().to_string())
                        .unwrap_or_default(),
                    body,
                };
                let nth = {
                    let mut all = seen2
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    all.push(one.clone());
                    all.iter().filter(|s| s.path == one.path).count()
                };
                let (status, text) = reply(&one, nth);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
            }
        });
        (base, seen)
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-data")
            .join(format!("twitch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test dir");
        dir
    }

    const FAKE_TOKEN_JSON: &str = r#"{"access_token":"useraccess","refresh_token":"userrefresh","expires_at":1,"user_id":"42","login":"someone"}"#;

    /// 偽のサーバーに向けた Twitch。プロキシの設定に左右されないようにする。
    fn twitch_for_test(dir: &std::path::Path, base: &str) -> Twitch {
        let mut tw = Twitch::build(dir, base, base);
        tw.http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client");
        tw
    }

    fn count(seen: &Arc<Mutex<Vec<Seen>>>, path_start: &str) -> usize {
        seen.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|s| s.path.starts_with(path_start))
            .count()
    }

    #[test]
    fn without_secret_file_the_login_token_is_used() {
        let dir = temp_dir("login-mode");
        std::fs::write(dir.join("client_id.txt"), "cid123").expect("write");
        std::fs::write(dir.join("token.json"), FAKE_TOKEN_JSON).expect("write");
        let tw = Twitch::build(&dir, "http://127.0.0.1:1/", "http://127.0.0.1:1/");
        assert!(!tw.no_login());
        let user = tauri::async_runtime::block_on(tw.user());
        assert_eq!(user, Some(("42".to_string(), "someone".to_string())));
    }

    #[test]
    fn no_login_mode_gets_an_app_token_and_calls_helix_with_it() {
        let dir = temp_dir("app-mode");
        std::fs::write(dir.join("client_id.txt"), "cid123").expect("write");
        std::fs::write(dir.join("client_secret.txt"), "\u{feff}sec456\r\n").expect("write");
        let (base, seen) = mock_server(|s, _| {
            if s.path == "/token" {
                (
                    200,
                    r#"{"access_token":"apptok1","expires_in":5000000,"token_type":"bearer"}"#
                        .into(),
                )
            } else {
                (200, r#"{"data":[{"id":"1"}]}"#.into())
            }
        });
        let tw = twitch_for_test(&dir, &base);
        assert!(tw.no_login());
        let v = tauri::async_runtime::block_on(tw.get("streams", &[("first", "1".to_string())]))
            .expect("get");
        assert_eq!(v["data"][0]["id"], "1");
        // 2 回目は、トークンを取り直さない
        tauri::async_runtime::block_on(tw.get("games/top", &[])).expect("get");
        let all = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(all.iter().filter(|s| s.path == "/token").count(), 1);
        let token_req = &all[0];
        assert_eq!(token_req.method, "POST");
        for part in [
            "client_id=cid123",
            "client_secret=sec456",
            "grant_type=client_credentials",
        ] {
            assert!(token_req.body.contains(part), "本文に {part} が無い");
        }
        assert_eq!(all[1].method, "GET");
        assert!(all[1].path.starts_with("/streams?first=1"));
        assert_eq!(all[1].auth, "Bearer apptok1");
    }

    #[test]
    fn no_login_mode_never_touches_the_login_token_file() {
        let dir = temp_dir("app-mode-token-file");
        std::fs::write(dir.join("client_id.txt"), "cid123").expect("write");
        std::fs::write(dir.join("client_secret.txt"), "sec456").expect("write");
        std::fs::write(dir.join("token.json"), FAKE_TOKEN_JSON).expect("write");
        // Helix は、いつも 401 を返す(ログインして使うときなら、token.json を消す道)
        let (base, _seen) = mock_server(|s, _| {
            if s.path == "/token" {
                (200, r#"{"access_token":"apptok","expires_in":10}"#.into())
            } else {
                (
                    401,
                    r#"{"status":401,"message":"invalid access token"}"#.into(),
                )
            }
        });
        let tw = twitch_for_test(&dir, &base);
        tauri::async_runtime::block_on(async {
            assert_eq!(tw.user().await, None, "ログインの情報は読まない");
            assert!(tw.get("streams", &[]).await.is_err());
            tw.validate().await;
            tw.logout().await;
            assert!(tw.start_device().await.is_err(), "ログインは始めない");
            assert!(tw.followed_ids().await.is_err());
        });
        assert!(!tw.take_lost(), "「ログインが切れました」の通知は出さない");
        let after =
            std::fs::read_to_string(dir.join("token.json")).expect("token.json が残っている");
        assert_eq!(after, FAKE_TOKEN_JSON);
    }

    #[test]
    fn rejected_app_token_is_reissued_once_and_then_it_stops() {
        let dir = temp_dir("app-mode-401");
        std::fs::write(dir.join("client_id.txt"), "cid123").expect("write");
        std::fs::write(dir.join("client_secret.txt"), "sec456").expect("write");
        // 1 つ目のトークンは断られ、取り直した 2 つ目は通る
        let (base, seen) = mock_server(|s, nth| {
            if s.path == "/token" {
                (
                    200,
                    format!(r#"{{"access_token":"apptok{nth}","expires_in":10}}"#),
                )
            } else if s.auth == "Bearer apptok1" {
                (
                    401,
                    r#"{"status":401,"message":"invalid access token"}"#.into(),
                )
            } else {
                (200, r#"{"data":[]}"#.into())
            }
        });
        let tw = twitch_for_test(&dir, &base);
        tauri::async_runtime::block_on(tw.get("streams", &[])).expect("2 つ目のトークンで通る");
        assert_eq!(count(&seen, "/token"), 2);
        assert_eq!(count(&seen, "/streams"), 2);

        // いつも断られるときは、取り直しは 1 回だけで、エラーにして止まる
        let dir = temp_dir("app-mode-401-always");
        std::fs::write(dir.join("client_id.txt"), "cid123").expect("write");
        std::fs::write(dir.join("client_secret.txt"), "sec456").expect("write");
        let (base, seen) = mock_server(|s, nth| {
            if s.path == "/token" {
                (
                    200,
                    format!(r#"{{"access_token":"apptok{nth}","expires_in":10}}"#),
                )
            } else {
                (
                    401,
                    r#"{"status":401,"message":"invalid access token"}"#.into(),
                )
            }
        });
        let tw = twitch_for_test(&dir, &base);
        let err = tauri::async_runtime::block_on(tw.get("streams", &[])).expect_err("エラーになる");
        assert!(err.contains("401"), "{err}");
        assert_eq!(count(&seen, "/token"), 2);
        assert_eq!(count(&seen, "/streams"), 2);
    }

    #[test]
    fn wrong_secret_gives_an_error_that_does_not_show_the_secret() {
        let dir = temp_dir("app-mode-wrong-secret");
        std::fs::write(dir.join("client_id.txt"), "cid123").expect("write");
        std::fs::write(dir.join("client_secret.txt"), "topsecretvalue9").expect("write");
        let (base, seen) = mock_server(|_, _| {
            (
                403,
                r#"{"status":403,"message":"invalid client secret"}"#.into(),
            )
        });
        let tw = twitch_for_test(&dir, &base);
        let err = tauri::async_runtime::block_on(tw.get("streams", &[])).expect_err("エラーになる");
        assert!(err.contains("client_secret.txt"), "{err}");
        assert!(
            !err.contains("topsecretvalue9"),
            "エラーの文に Client Secret を入れない"
        );
        assert_eq!(
            count(&seen, "/streams"),
            0,
            "トークンが無いまま Helix を呼ばない"
        );
    }

    #[test]
    fn unreadable_secret_file_stays_in_no_login_mode_and_sends_nothing() {
        let dir = temp_dir("app-mode-bad-file");
        std::fs::write(dir.join("client_id.txt"), "cid123").expect("write");
        std::fs::write(dir.join("client_secret.txt"), "これは secret ではない").expect("write");
        std::fs::write(dir.join("token.json"), FAKE_TOKEN_JSON).expect("write");
        let (base, seen) = mock_server(|_, _| (200, "{}".into()));
        let tw = twitch_for_test(&dir, &base);
        // 黙ってログインの使い方に戻らない
        assert!(tw.no_login());
        let err = tauri::async_runtime::block_on(tw.get("streams", &[])).expect_err("エラーになる");
        assert!(err.contains("client_secret.txt"), "{err}");
        assert!(seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.join("token.json")).expect("残っている"),
            FAKE_TOKEN_JSON
        );
    }

    #[test]
    fn key_files_accept_only_plain_letters_and_digits() {
        assert_eq!(
            clean_key("\u{feff} abc123 \r\n"),
            Some("abc123".to_string())
        );
        assert_eq!(clean_key(""), None);
        assert_eq!(clean_key("abc 123"), None);
        assert_eq!(clean_key("abc\n123"), None);
    }

    #[test]
    fn one_bad_stream_does_not_empty_the_page() {
        let data = serde_json::json!([
            {"user_id": "1", "viewer_count": 5, "game_id": "10"},
            {"user_id": "2", "viewer_count": null},
            {"user_id": "3", "viewer_count": 7, "tags": null},
            "壊れた値"
        ]);
        let (ok, bad) = parse_streams(&data);
        assert_eq!(
            ok.iter().map(|s| s.user_id.as_str()).collect::<Vec<_>>(),
            vec!["1", "3"]
        );
        assert_eq!(bad, 2);
        // data が配列でないときは 0 件
        assert_eq!(parse_streams(&serde_json::Value::Null).0.len(), 0);
    }
}
