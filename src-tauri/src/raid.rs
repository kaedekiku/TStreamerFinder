//! レイド先の候補。自分の配信を終えるときに、近い規模の日本語の配信を、レイドしやすい順に並べる。
//! 並べ方の考え方:
//! - いちばん効くのは規模の近さ。設定の視聴者数の範囲に入っていれば 0、外れていれば、
//!   範囲の端から何倍離れているか(対数)を距離にする。
//! - そのうえで、♥・フォロー中・自分と同じカテゴリー・配信を始めて間もない(まだ続きそう)を少しずつ前に出す。
//!   長く配信している人は、もうすぐ終わるかもしれないので少し後ろにする。

use serde::Serialize;

/// 候補 1 件の材料。
pub struct RaidInput {
    pub viewers: u32,
    pub liked: bool,
    pub followed: bool,
    pub same_category: bool,
    /// 配信を始めてからの分(分からなければ None)
    pub minutes_live: Option<i64>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct RaidScore {
    /// 小さいほど前に出す
    pub score: f64,
    /// 画面に出す理由(例: 「範囲内」「♥」「同じカテゴリー」)
    pub reasons: Vec<String>,
}

const BONUS_LIKED: f64 = 0.5;
const BONUS_FOLLOWED: f64 = 0.35;
const BONUS_SAME_CATEGORY: f64 = 0.25;
const BONUS_JUST_STARTED: f64 = 0.2;
const PENALTY_LONG_LIVE: f64 = 0.2;

/// 視聴者数が範囲からどれだけ離れているか(範囲内なら 0。端の何倍離れているかの対数)。
pub fn size_distance(viewers: u32, min: u32, max: u32) -> f64 {
    let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
    let v = viewers as f64 + 1.0;
    if viewers < lo {
        (lo as f64 + 1.0).ln() - v.ln()
    } else if viewers > hi {
        v.ln() - (hi as f64 + 1.0).ln()
    } else {
        0.0
    }
}

pub fn raid_score(c: &RaidInput, min: u32, max: u32) -> RaidScore {
    let d = size_distance(c.viewers, min, max);
    let mut score = d;
    let mut reasons = Vec::new();
    if d == 0.0 {
        reasons.push("範囲内".to_string());
    } else if c.viewers < min.min(max) {
        reasons.push("少なめ".to_string());
    } else {
        reasons.push("多め".to_string());
    }
    if c.liked {
        score -= BONUS_LIKED;
        reasons.push("♥".to_string());
    }
    if c.followed {
        score -= BONUS_FOLLOWED;
        reasons.push("フォロー中".to_string());
    }
    if c.same_category {
        score -= BONUS_SAME_CATEGORY;
        reasons.push("同じカテゴリー".to_string());
    }
    match c.minutes_live {
        Some(m) if m < 60 => {
            score -= BONUS_JUST_STARTED;
            reasons.push("始めたばかり".to_string());
        }
        Some(m) if m >= 6 * 60 => {
            score += PENALTY_LONG_LIVE;
            reasons.push("長時間の配信".to_string());
        }
        _ => {}
    }
    RaidScore { score, reasons }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(viewers: u32) -> RaidInput {
        RaidInput {
            viewers,
            liked: false,
            followed: false,
            same_category: false,
            minutes_live: Some(120),
        }
    }

    #[test]
    fn inside_the_range_is_closest_and_distance_grows_with_the_ratio() {
        assert_eq!(size_distance(5, 3, 10), 0.0);
        assert_eq!(size_distance(3, 3, 10), 0.0);
        assert_eq!(size_distance(10, 3, 10), 0.0);
        // 上に 2 倍と、下に 1/2 倍は、同じくらい離れている
        let up = size_distance(21, 3, 10);
        let down = size_distance(1, 3, 10);
        assert!((up - down).abs() < 0.05, "{up} {down}");
        assert!(size_distance(100, 3, 10) > up);
        // 範囲の上下が逆に入っていても同じ
        assert_eq!(size_distance(5, 10, 3), 0.0);
    }

    #[test]
    fn size_comes_first_and_bonuses_break_ties() {
        let plain_in = raid_score(&input(5), 3, 10);
        let mut liked_in = input(5);
        liked_in.liked = true;
        let liked_in = raid_score(&liked_in, 3, 10);
        assert!(liked_in.score < plain_in.score);
        assert_eq!(liked_in.reasons, vec!["範囲内", "♥"]);
        // 範囲から 10 倍も離れた ♥ より、範囲内の配信が前
        let mut liked_far = input(110);
        liked_far.liked = true;
        liked_far.followed = true;
        assert!(raid_score(&liked_far, 3, 10).score > plain_in.score);
    }

    #[test]
    fn just_started_goes_up_and_long_streams_go_down() {
        let mut fresh = input(5);
        fresh.minutes_live = Some(20);
        let mut long = input(5);
        long.minutes_live = Some(7 * 60);
        let base = raid_score(&input(5), 3, 10).score;
        assert!(raid_score(&fresh, 3, 10).score < base);
        assert!(raid_score(&long, 3, 10).score > base);
        assert!(raid_score(&long, 3, 10)
            .reasons
            .contains(&"長時間の配信".to_string()));
    }
}
