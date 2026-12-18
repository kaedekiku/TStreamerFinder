use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 一時ファイルに書いてから置き換える。途中で落ちても壊れたファイルが残らない。
/// 一時ファイルの名前は呼ぶたびに変える(同じ名前だと、重なった2つの書き込みが互いの一時ファイルを壊す)。
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!("{base}.{}-{seq}.tmp", std::process::id()));
    let result = write_then_rename(&tmp, path, bytes);
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn write_then_rename(tmp: &Path, path: &Path, bytes: &[u8]) -> Result<(), String> {
    {
        let mut f = std::fs::File::create(tmp).map_err(|e| e.to_string())?;
        f.write_all(bytes).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
    }
    // Windows では、ウイルス対策ソフトなどが置き換え先を一瞬つかんでいて失敗することがあるので、少し待って2回までやり直す
    let mut tries = 0;
    loop {
        match std::fs::rename(tmp, path) {
            Ok(()) => return Ok(()),
            Err(_) if tries < 2 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_writes_leave_one_whole_file_and_no_temp_files() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-data")
            .join(format!("write-atomic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test dir");
        let path = dir.join("settings.json");
        // 8 つのスレッドが同じファイルへ同時に書く。前は一時ファイルの名前が1つだったので、
        // 書きかけの一時ファイルを別のスレッドが置き換えたり、置き換えに失敗したりした
        let handles: Vec<_> = (0..8)
            .map(|t| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let body = format!("{t}:").repeat(2000);
                    for _ in 0..20 {
                        write_atomic(&path, body.as_bytes()).expect("write");
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("thread");
        }
        let text = std::fs::read_to_string(&path).expect("read");
        let first = text.split(':').next().unwrap_or("").to_string();
        assert_eq!(
            text,
            format!("{first}:").repeat(2000),
            "1 つの書き込みの中身だけが残る"
        );
        let left: Vec<_> = std::fs::read_dir(&dir)
            .expect("list")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "一時ファイルが残っている: {left:?}");
    }
}
