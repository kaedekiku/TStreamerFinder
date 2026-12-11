use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 一時ファイルに書いてから置き換える。途中で落ちても壊れたファイルが残らない。
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        f.write_all(bytes).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

pub fn init_log(data_dir: &Path) {
    let _ = LOG_PATH.set(data_dir.join("app.log"));
}

/// ログ。トークンや Client ID は渡さないこと。
pub fn log(msg: &str) {
    let Some(path) = LOG_PATH.get() else { return };
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() > 1_000_000 {
            let _ = std::fs::rename(path, path.with_extension("log.old"));
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let t = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = writeln!(f, "{t} {msg}");
    }
}
