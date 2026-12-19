//! 「似ている順」の並べ方。♥ を付けた配信者のジャンル・タグ・配信を始める時刻に近いほど上に、
//! ✕ を付けた配信者のジャンル・タグに近いほど下にする。
//! 一覧に出すか(matches)には関わらない。並べ方と、カードに出す理由の文だけに使う。

use crate::db::MarkProfile;
use crate::twitch::HelixStream;
use std::collections::HashMap;

#[derive(Default)]
struct Side {
    /// ジャンル ID → 近さ(0〜1。その配信者たちの中で、そのジャンルが占める割合の平均)
    games: HashMap<String, f64>,
    /// タグ(小文字) → そのタグを持つ配信者の割合(0〜1)
    tags: HashMap<String, f64>,
    /// 時刻(0〜23) → 配信を始めた割合(0〜1)
    hours: Vec<f64>,
    n: usize,
}

impl Side {
    fn build(profiles: &[&MarkProfile]) -> Side {
        let mut side = Side {
            hours: vec![0.0; 24],
            n: profiles.len(),
            ..Default::default()
        };
        if profiles.is_empty() {
            return side;
        }
        let n = profiles.len() as f64;
        let mut with_hours = 0.0;
        let mut hours = vec![0.0; 24];
        for p in profiles {
            let total: f64 = p.games.values().sum();
            if total > 0.0 {
                for (g, c) in &p.games {
                    *side.games.entry(g.clone()).or_default() += c / total / n;
                }
            }
            let mut seen = std::collections::HashSet::new();
            for t in &p.tags {
                let t = t.to_lowercase();
                if seen.insert(t.clone()) {
                    *side.tags.entry(t).or_default() += 1.0 / n;
                }
            }
            let ht: i64 = p.hours.iter().sum();
            if ht > 0 {
                with_hours += 1.0;
                for (h, v) in p.hours.iter().enumerate().take(24) {
                    hours[h] += *v as f64 / ht as f64;
                }
            }
        }
        if with_hours > 0.0 {
            side.hours = hours.into_iter().map(|v| v / with_hours).collect();
        }
        side
    }

    fn game(&self, st: &HelixStream) -> f64 {
        self.games.get(&st.game_id).copied().unwrap_or(0.0)
    }

    /// 一致したタグの近さの合計(上限 1.5)と、一致したタグ
    fn tags<'a>(&self, st: &'a HelixStream) -> (f64, Vec<&'a str>) {
        let mut sum = 0.0;
        let mut hit = vec![];
        for t in st.tags.as_deref().unwrap_or(&[]) {
            if let Some(v) = self.tags.get(&t.to_lowercase()) {
                sum += v;
                hit.push(t.as_str());
            }
        }
        (sum.min(1.5), hit)
    }

    /// 配信を始めた時刻の前後1時間を含めた割合
    fn hour(&self, st: &HelixStream) -> f64 {
        let Some((h, _)) = crate::db::local_hour_wd(&st.started_at) else {
            return 0.0;
        };
        (0..3)
            .map(|d| self.hours[(h + 23 + d) % 24])
            .sum::<f64>()
            .min(1.0)
    }
}

pub struct Scorer {
    pos: Side,
    neg: Side,
    fav_games: std::collections::HashSet<String>,
    fav_tags: std::collections::HashSet<String>,
    followed_ids: std::collections::HashSet<String>,
}

impl Scorer {
    pub fn new(profiles: &[MarkProfile]) -> Scorer {
        let pos: Vec<&MarkProfile> = profiles.iter().filter(|p| p.mark > 0).collect();
        let neg: Vec<&MarkProfile> = profiles.iter().filter(|p| p.mark < 0).collect();
        Scorer {
            pos: Side::build(&pos),
            neg: Side::build(&neg),
            fav_games: Default::default(),
            fav_tags: Default::default(),
            followed_ids: Default::default(),
        }
    }

    /// ♥ を付けた配信者がいるか(いなければ「似ている順」は使えない)
    pub fn has_liked(&self) -> bool {
        self.pos.n > 0
    }

    pub fn score(&self, st: &HelixStream) -> f64 {
        let (pt, _) = self.pos.tags(st);
        let (nt, _) = self.neg.tags(st);
        3.0 * self.pos.game(st) + 2.0 * pt + 1.0 * self.pos.hour(st)
            - 2.0 * self.neg.game(st)
            - 1.5 * nt
    }

    /// 「おすすめ順」用の材料(好きなカテゴリ・フォロー中タグ・フォロー中チャンネル)を足す。
    pub fn with_context(
        mut self,
        fav_games: &[String],
        fav_tags: &[String],
        followed_ids: &[String],
    ) -> Scorer {
        self.fav_games = fav_games.iter().cloned().collect();
        self.fav_tags = fav_tags.iter().map(|t| t.to_lowercase()).collect();
        self.followed_ids = followed_ids.iter().cloned().collect();
        self
    }

    fn fav_tag_hits<'a>(&self, st: &'a HelixStream) -> Vec<&'a str> {
        st.tags
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|t| self.fav_tags.contains(&t.to_lowercase()))
            .map(|t| t.as_str())
            .collect()
    }

    /// 「おすすめ順」の点数。似ている順の点数に、好きなカテゴリ・フォロー中タグ・
    /// フォロー中チャンネル・小規模配信の好み・以前見かけたことを足す。
    /// 本家 Twitch のおすすめとは無関係で、アプリ内の材料だけで決まる。
    pub fn score_recommended(&self, st: &HelixStream, seen_before: bool) -> f64 {
        let mut v = self.score(st);
        if self.fav_games.contains(&st.game_id) {
            v += 2.5;
        }
        v += (self.fav_tag_hits(st).len() as f64 * 1.5).min(3.0);
        if self.followed_ids.contains(&st.user_id) {
            v += 1.0;
        }
        // 小規模中心の好み: 10人以下を少し上げ、人数が多いほど緩やかに下げる
        if st.viewer_count <= 10 {
            v += 0.8;
        }
        if st.viewer_count <= 3 {
            v += 0.4;
        }
        if st.viewer_count > 10 {
            v -= ((st.viewer_count as f64) / 10.0).ln().min(2.0);
        }
        if seen_before {
            v += 0.3;
        }
        v
    }

    /// 「おすすめ順」でカードに出す理由。理由が無ければ None。
    pub fn reason_recommended(&self, st: &HelixStream, seen_before: bool) -> Option<String> {
        let mut parts = vec![];
        if self.fav_games.contains(&st.game_id) && !st.game_name.is_empty() {
            parts.push(format!("好きなカテゴリー「{}」", st.game_name));
        }
        let hits = self.fav_tag_hits(st);
        if !hits.is_empty() {
            parts.push(format!(
                "フォロー中タグ{}",
                hits.iter()
                    .take(3)
                    .map(|t| format!("「{t}」"))
                    .collect::<Vec<_>>()
                    .join("")
            ));
        }
        if self.pos.game(st) > 0.0
            && !self.fav_games.contains(&st.game_id)
            && !st.game_name.is_empty()
        {
            parts.push(format!("♥と共通カテゴリ「{}」", st.game_name));
        }
        let (_, hit) = self.pos.tags(st);
        let hit: Vec<_> = hit
            .into_iter()
            .filter(|t| !self.fav_tags.contains(&t.to_lowercase()))
            .collect();
        if !hit.is_empty() {
            parts.push(format!(
                "♥と共通タグ{}",
                hit.iter()
                    .take(3)
                    .map(|t| format!("「{t}」"))
                    .collect::<Vec<_>>()
                    .join("")
            ));
        }
        if self.followed_ids.contains(&st.user_id) {
            parts.push("フォロー中".into());
        }
        if self.pos.hour(st) >= 0.25 {
            parts.push("♥と近い時間帯".into());
        }
        if seen_before {
            parts.push("以前見かけた".into());
        }
        if st.viewer_count <= 10 {
            parts.push("小規模配信".into());
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!("おすすめ: {}", parts.join("・")))
        }
    }

    /// カードに出す「何が似ているか」の短い文。似ている点が無ければ None。
    pub fn reason(&self, st: &HelixStream) -> Option<String> {
        let mut parts = vec![];
        if self.pos.game(st) > 0.0 && !st.game_name.is_empty() {
            parts.push(format!("カテゴリー「{}」", st.game_name));
        }
        let (_, hit) = self.pos.tags(st);
        if !hit.is_empty() {
            let shown: Vec<String> = hit.iter().take(3).map(|t| format!("「{t}」")).collect();
            parts.push(format!("タグ{}", shown.join("")));
        }
        if self.pos.hour(st) >= 0.25 {
            parts.push("始める時間帯".into());
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!("♥ と似ている: {}", parts.join("・")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(game_id: &str, tags: &[&str]) -> HelixStream {
        HelixStream {
            id: "s".into(),
            user_id: "u".into(),
            user_login: "u".into(),
            user_name: "u".into(),
            game_id: game_id.into(),
            game_name: format!("game {game_id}"),
            title: String::new(),
            tags: Some(tags.iter().map(|t| t.to_string()).collect()),
            viewer_count: 1,
            started_at: "not a time".into(),
            language: "ja".into(),
            thumbnail_url: String::new(),
        }
    }

    fn profile(mark: i32, game_id: &str, tags: &[&str]) -> MarkProfile {
        MarkProfile {
            mark,
            games: HashMap::from([(game_id.to_string(), 1.0)]),
            tags: tags.iter().map(|t| t.to_string()).collect(),
            hours: vec![0; 24],
        }
    }

    #[test]
    fn no_liked_channels_means_similar_sort_is_unavailable() {
        let sc = Scorer::new(&[profile(-1, "9", &[])]);
        assert!(!sc.has_liked());
        assert!(Scorer::new(&[profile(1, "9", &[])]).has_liked());
    }

    #[test]
    fn liked_game_and_tag_raise_the_score_and_hidden_ones_lower_it() {
        let sc = Scorer::new(&[profile(1, "1", &["雑談"]), profile(-1, "2", &["FPS"])]);
        let like = sc.score(&stream("1", &["雑談"]));
        let plain = sc.score(&stream("3", &[]));
        let dislike = sc.score(&stream("2", &["fps"]));
        assert!(like > plain, "{like} > {plain}");
        assert!(plain > dislike, "{plain} > {dislike}");
        assert_eq!(plain, 0.0);
    }

    #[test]
    fn recommended_uses_fav_game_tags_and_small_viewers() {
        let sc = Scorer::new(&[profile(1, "1", &["雑談"])]).with_context(
            &["5".into()],
            &["日本語".into()],
            &[],
        );
        let fav = sc.score_recommended(&stream("5", &["日本語"]), false);
        let plain = sc.score_recommended(&stream("3", &[]), false);
        assert!(fav > plain);
        let r = sc
            .reason_recommended(&stream("5", &["日本語"]), true)
            .expect("reason");
        assert!(
            r.contains("好きなカテゴリー") && r.contains("日本語") && r.contains("以前見かけた"),
            "{r}"
        );
    }

    #[test]
    fn reason_names_what_matched_and_is_none_without_a_match() {
        let sc = Scorer::new(&[profile(1, "1", &["雑談"])]);
        let r = sc.reason(&stream("1", &["雑談"])).expect("reason");
        assert!(r.contains("game 1") && r.contains("雑談"), "{r}");
        assert!(sc.reason(&stream("3", &["料理"])).is_none());
    }
}
