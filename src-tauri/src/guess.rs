//! Guess the community score (backlog idea 43, PRD 4.33).
//!
//! A round shows titles one at a time and asks for each one's AniList
//! average. Titles come from the library or from AniList's popular ones
//! that aren't in it. Nothing here writes a score or anything else: a
//! guess never leaves the page.

use std::collections::HashSet;

use crate::anilist::Draws;

/// How many titles a round asks about.
pub const ROUND: usize = 10;
/// The most recently asked titles the page may ask to leave out.
pub const MAX_EXCLUDE: usize = 200;
/// "Not on my list" draws from one random page of AniList's most popular
/// titles: this many pages of this many titles.
pub const CATALOG_PAGES: usize = 20;
pub const CATALOG_PER_PAGE: usize = 50;

/// FR-193: up to `ROUND` of `ids` in random order. Titles in `recent` only
/// come back when the others don't fill the round.
pub fn pick(ids: &[i64], recent: &HashSet<i64>, draws: &mut Draws) -> Vec<i64> {
    let (mut old, mut fresh): (Vec<i64>, Vec<i64>) = ids.iter().partition(|id| recent.contains(id));
    shuffle(&mut fresh, draws);
    shuffle(&mut old, draws);
    let mut round: Vec<i64> = fresh.into_iter().chain(old).take(ROUND).collect();
    // So a repeat isn't always the last question.
    shuffle(&mut round, draws);
    round
}

fn shuffle(v: &mut [i64], draws: &mut Draws) {
    for i in (1..v.len()).rev() {
        v.swap(i, draws.below(i + 1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_round_is_ten_different_titles_and_follows_its_roll() {
        let ids: Vec<i64> = (1..=40).collect();
        let none = HashSet::new();
        let a = pick(&ids, &none, &mut Draws::new(0.3));
        assert_eq!(a.len(), ROUND);
        assert_eq!(a.iter().collect::<HashSet<_>>().len(), ROUND);
        assert_eq!(a, pick(&ids, &none, &mut Draws::new(0.3)));
        assert_ne!(a, pick(&ids, &none, &mut Draws::new(0.7)));
    }

    #[test]
    fn recent_titles_only_fill_what_is_missing() {
        let ids: Vec<i64> = (1..=14).collect();
        let recent: HashSet<i64> = (1..=4).collect();
        for i in 0..20 {
            let round = pick(&ids, &recent, &mut Draws::new(i as f64 / 20.0));
            assert!(round.iter().all(|id| !recent.contains(id)), "{round:?}");
        }
        let recent: HashSet<i64> = (1..=8).collect();
        let round = pick(&ids, &recent, &mut Draws::new(0.5));
        assert_eq!(round.len(), ROUND);
        assert!((9..=14).all(|id| round.contains(&id)), "{round:?}");
        assert_eq!(pick(&[5, 6], &recent, &mut Draws::new(0.5)).len(), 2);
        assert!(pick(&[], &recent, &mut Draws::new(0.5)).is_empty());
    }
}
