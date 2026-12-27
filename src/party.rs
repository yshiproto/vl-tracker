//! Who is queued together. Riot doesn't expose other players' parties, but finished matches carry a
//! party ID, so players on one side who shared a party in recent matches are very likely partied now.

use std::collections::HashMap;

use crate::impact::MatchDto;
use crate::model::Roster;

/// Players who shared a party with `puuid` in `matches`, with the number of matches.
pub fn mates(matches: &[MatchDto], puuid: &str) -> HashMap<String, u32> {
    let mut out = HashMap::new();
    for m in matches {
        let Some(party) = m.players.iter().find(|p| p.puuid == puuid).map(|p| p.party_id.as_str()) else { continue };
        if party.is_empty() {
            continue;
        }
        for p in m.players.iter().filter(|p| p.party_id == party && p.puuid != puuid) {
            *out.entry(p.puuid.clone()).or_default() += 1;
        }
    }
    out
}

/// Numbers the likely parties in a lobby from 0, in roster order: puuid → party. Players alone or
/// with nobody known are absent. Hidden players are never linked, even through someone else's
/// history.
pub fn groups(roster: &Roster, queued_together: impl Fn(&str, &str) -> bool) -> HashMap<String, usize> {
    let slots: Vec<_> = roster.slots.iter().filter(|s| !s.hidden).collect();
    if roster.ffa {
        return HashMap::new();
    }
    // Each player starts alone; every link merges two groups.
    let mut group: Vec<usize> = (0..slots.len()).collect();
    for (i, a) in slots.iter().enumerate() {
        for (j, b) in slots[..i].iter().enumerate() {
            if a.side == b.side && (queued_together(&a.puuid, &b.puuid) || queued_together(&b.puuid, &a.puuid)) {
                let (from, to) = (group[i], group[j]);
                group.iter_mut().filter(|g| **g == from).for_each(|g| *g = to);
            }
        }
    }
    let mut numbers = HashMap::new();
    let mut out = HashMap::new();
    for (slot, g) in slots.iter().zip(&group) {
        if group.iter().filter(|x| *x == g).count() > 1 {
            let next = numbers.len();
            out.insert(slot.puuid.clone(), *numbers.entry(*g).or_insert(next));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Side, Slot};

    fn slot(puuid: &str, side: Side, hidden: bool) -> Slot {
        Slot { puuid: puuid.into(), side, agent: None, locked: true, hidden, is_self: false }
    }

    fn roster(slots: Vec<Slot>) -> Roster {
        Roster { match_id: "m".into(), ffa: false, map: String::new(), slots }
    }

    #[test]
    fn links_chain_within_a_side_and_skip_hidden_players() {
        let r = roster(vec![
            slot("solo", Side::Ally, false),
            slot("a", Side::Ally, false),
            slot("b", Side::Ally, false),
            slot("c", Side::Ally, false),
            slot("ghost", Side::Ally, true),
            slot("e1", Side::Enemy, false),
            slot("e2", Side::Enemy, false),
        ]);
        // a–b and b–c are known (one direction each); a–e1 queued once but are opponents now.
        let links = [("a", "b"), ("c", "b"), ("a", "e1"), ("solo", "ghost"), ("e2", "e1")];
        let g = groups(&r, |x, y| links.contains(&(x, y)));
        assert_eq!((g["a"], g["b"], g["c"]), (0, 0, 0));
        assert_eq!((g["e1"], g["e2"]), (1, 1));
        assert!(!g.contains_key("solo") && !g.contains_key("ghost"));
    }

    #[test]
    fn mates_share_the_players_own_party() {
        let json = r#"{"metadata":{"match_id":"m"},"players":[
            {"puuid":"me","party_id":"p1"},{"puuid":"duo","party_id":"p1"},{"puuid":"other","party_id":"p2"}]}"#;
        let m: MatchDto = serde_json::from_str(json).unwrap();
        assert_eq!(mates(std::slice::from_ref(&m), "me"), HashMap::from([("duo".to_owned(), 1)]));
        assert!(mates(std::slice::from_ref(&m), "other").is_empty());
    }
}
