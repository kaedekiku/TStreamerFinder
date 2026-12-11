//! 窓の大きさと位置を data/window.json に残し、次の起動で戻す。
//! - 覚えるのは、最大化も最小化もしていないときの大きさと位置、それと最大化していたかどうか。
//! - 書き出すのは、窓を閉じた(トレイに隠した)とき、ほかの窓に切り替えたとき、トレイから終了したとき。
//! - 位置は、今つながっている画面に窓の上の端が入るときだけ戻す(外した画面の外に出てしまわないように)。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::{PhysicalPosition, PhysicalSize, WebviewWindow, Window};

const FILE: &str = "window.json";
/// これより小さい・大きい値は、壊れた記録として使わない(単位は画面の点)。
const MIN_W: u32 = 300;
const MIN_H: u32 = 200;
const MAX_SIDE: u32 = 20000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WinState {
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    pub maximized: bool,
}

/// 画面1枚の位置と大きさ。
#[derive(Clone, Copy, Debug)]
pub struct Screen {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl WinState {
    pub fn size_ok(&self) -> bool {
        (MIN_W..=MAX_SIDE).contains(&self.width) && (MIN_H..=MAX_SIDE).contains(&self.height)
    }

    /// 窓の上の端(題名の帯のあたり)が、どれかの画面に 100 点以上の幅で入っているか。
    /// 入っていれば、つかんで動かせる。
    pub fn reachable(&self, screens: &[Screen]) -> bool {
        let (l, r) = (self.x as i64, self.x as i64 + self.width as i64);
        let top = self.y as i64;
        screens.iter().any(|s| {
            let (sl, sr) = (s.x as i64, s.x as i64 + s.width as i64);
            let (st, sb) = (s.y as i64, s.y as i64 + s.height as i64);
            let overlap = r.min(sr) - l.max(sl);
            // 最大化を解いた窓は、上の端が画面より少し上に出ることがある
            overlap >= 100 && top >= st - 16 && top <= sb - 40
        })
    }
}

/// 今の窓の状態を覚えておく入れ物。app.manage で持たせる。
pub struct Tracker {
    path: PathBuf,
    cur: Mutex<Option<WinState>>,
    dirty: AtomicBool,
    /// 隠したまま起動したので、まだ最大化していない。初めて画面を出すときに最大化する。
    /// 立っているあいだは、窓からの知らせで状態を書き換えない(読み込んだ値を守る)。
    pending_max: AtomicBool,
}

impl Tracker {
    pub fn new(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE);
        let cur = load(&path);
        Tracker {
            path,
            cur: Mutex::new(cur),
            dirty: AtomicBool::new(false),
            pending_max: AtomicBool::new(false),
        }
    }

    fn get(&self) -> Option<WinState> {
        *self
            .cur
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 起動したときに、覚えていた大きさと位置を窓に当てる(窓はまだ見せていない)。
    /// 最大化は、窓を見せたあとに apply_maximize でする。
    pub fn restore(&self, win: &WebviewWindow, start_hidden: bool) {
        let Some(st) = self.get() else { return };
        if !st.size_ok() {
            return;
        }
        // この先の set_size / set_position の知らせで、読み込んだ値を書き換えない
        self.pending_max.store(true, Ordering::SeqCst);
        let _ = win.set_size(PhysicalSize::new(st.width, st.height));
        let screens: Vec<Screen> = win
            .available_monitors()
            .unwrap_or_default()
            .iter()
            .map(|m| Screen {
                x: m.position().x,
                y: m.position().y,
                width: m.size().width,
                height: m.size().height,
            })
            .collect();
        if st.reachable(&screens) {
            let _ = win.set_position(PhysicalPosition::new(st.x, st.y));
        }
        // 最大化していなかったときは、ここで終わり。最大化していて、隠したまま起動したときは、
        // 初めて画面を出すとき(show_main)まで持ち越す
        if !(st.maximized && start_hidden) {
            self.pending_max.store(false, Ordering::SeqCst);
        }
    }

    /// 窓を見せた直後に呼ぶ。覚えていた状態が最大化なら、最大化する。
    pub fn apply_maximize(&self, win: &WebviewWindow) {
        let want = self.get().map(|s| s.maximized).unwrap_or(false);
        let was_pending = self.pending_max.swap(false, Ordering::SeqCst);
        if want && (was_pending || !win.is_maximized().unwrap_or(false)) {
            let _ = win.maximize();
        }
    }

    /// 窓の大きさか位置が変わったときに呼ぶ。
    pub fn update(&self, window: &Window) {
        if self.pending_max.load(Ordering::SeqCst) {
            return;
        }
        // 最小化のあいだは、大きさ 0・位置 -32000 が来るので使わない
        if window.is_minimized().unwrap_or(false) || !window.is_visible().unwrap_or(true) {
            return;
        }
        let maximized = window.is_maximized().unwrap_or(false);
        let mut cur = self
            .cur
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next = cur.unwrap_or_default();
        next.maximized = maximized;
        if !maximized {
            // 最大化のあいだは、元の大きさと位置を残す(最大化を解いたときに戻る大きさ)
            if let (Ok(size), Ok(pos)) = (window.inner_size(), window.outer_position()) {
                let probe = WinState {
                    width: size.width,
                    height: size.height,
                    ..next
                };
                if probe.size_ok() && pos.x > -30000 && pos.y > -30000 {
                    next.width = size.width;
                    next.height = size.height;
                    next.x = pos.x;
                    next.y = pos.y;
                }
            }
        }
        if *cur != Some(next) && next.size_ok() {
            *cur = Some(next);
            self.dirty.store(true, Ordering::SeqCst);
        }
    }

    /// 変わっていれば window.json に書く。
    pub fn save(&self) {
        if !self.dirty.swap(false, Ordering::SeqCst) {
            return;
        }
        let Some(st) = self.get() else { return };
        match serde_json::to_vec(&st) {
            Ok(json) => {
                if let Err(e) = crate::util::write_atomic(&self.path, &json) {
                    crate::util::log(&format!("窓の大きさと位置を保存できませんでした: {e}"));
                }
            }
            Err(e) => crate::util::log(&format!("窓の大きさと位置を保存できませんでした: {e}")),
        }
    }
}

/// 読めない・壊れている・値がおかしいときは None(初めの大きさで開く)。
fn load(path: &Path) -> Option<WinState> {
    let text = std::fs::read_to_string(path).ok()?;
    let st: WinState = serde_json::from_str(&text).ok()?;
    st.size_ok().then_some(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL_HD: Screen = Screen {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };

    fn st(x: i32, y: i32, width: u32, height: u32) -> WinState {
        WinState {
            width,
            height,
            x,
            y,
            maximized: false,
        }
    }

    #[test]
    fn broken_sizes_are_not_used() {
        assert!(st(0, 0, 1280, 820).size_ok());
        assert!(!st(0, 0, 0, 0).size_ok());
        assert!(!st(0, 0, 1280, 50).size_ok());
        assert!(!st(0, 0, 90000, 820).size_ok());
    }

    #[test]
    fn position_is_restored_only_when_the_top_edge_is_on_a_screen() {
        let screens = [FULL_HD];
        assert!(st(100, 100, 1280, 820).reachable(&screens));
        // 右に半分はみ出していても、上の端が十分に入っていれば戻す
        assert!(st(1500, 200, 1280, 820).reachable(&screens));
        // 外した2枚目の画面にあった窓
        assert!(!st(2500, 100, 1280, 820).reachable(&screens));
        // 上の端が画面のずっと上・画面の下の端より下
        assert!(!st(100, -500, 1280, 820).reachable(&screens));
        assert!(!st(100, 1070, 1280, 820).reachable(&screens));
        // 画面が1枚も分からないときは戻さない
        assert!(!st(100, 100, 1280, 820).reachable(&[]));
        // 左に置いた2枚目の画面(位置が負)
        let two = [
            FULL_HD,
            Screen {
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
            },
        ];
        assert!(st(-1800, 50, 1280, 820).reachable(&two));
    }

    #[test]
    fn saved_file_round_trips_and_broken_file_is_ignored() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-data")
            .join(format!("winstate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test dir");
        // ファイルが無いときは、覚えている状態も無い
        let t = Tracker::new(&dir);
        assert_eq!(t.get(), None);
        // 変わっていないあいだは書かない
        t.save();
        assert!(!dir.join(FILE).exists());
        // 変わったら書き、次の起動で同じ値が読める
        let want = WinState {
            width: 1500,
            height: 900,
            x: -40,
            y: 30,
            maximized: true,
        };
        *t.cur.lock().unwrap() = Some(want);
        t.dirty.store(true, Ordering::SeqCst);
        t.save();
        assert_eq!(Tracker::new(&dir).get(), Some(want));
        // 壊れたファイルと、値がおかしいファイルは使わない
        std::fs::write(dir.join(FILE), "{ 壊れた").expect("write");
        assert_eq!(Tracker::new(&dir).get(), None);
        std::fs::write(dir.join(FILE), r#"{"width":10,"height":10}"#).expect("write");
        assert_eq!(Tracker::new(&dir).get(), None);
    }
}
