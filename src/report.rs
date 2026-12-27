//! Post-match report: everyone's scoreline and impact in one finished match.

use std::collections::HashSet;
use std::sync::Arc;

use crate::impact::{self, MatchDto, WinModel};
use crate::model::{MatchReport, ReportPlayer, Side};
use crate::val_assets::Assets;

/// Shorter matches are remakes or modes without real rounds (team deathmatch).
const MIN_ROUNDS: usize = 4;

/// `hidden` lists players who hid their name in the lobby; finished matches reveal it, so it is
/// withheld here. `None` when `me` didn't play or the mode has no rounds to report on.
pub fn build(
    m: &Arc<MatchDto>,
    me: &str,
    hidden: &HashSet<String>,
    model: &WinModel,
    assets: Option<&Assets>,
) -> Option<MatchReport> {
    let my_team = m.players.iter().find(|p| p.puuid == me)?.team_id.as_str();
    if m.rounds.len() < MIN_ROUNDS {
        return None;
    }
    let rounds = m.rounds.len() as u32;
    let rounds_won = m.rounds.iter().filter(|r| r.winning_team.as_deref() == Some(my_team)).count() as u32;
    let per_round = |total: i32| total as f32 / rounds as f32;

    let mut own_impact = None;
    let mut players: Vec<ReportPlayer> = m
        .players
        .iter()
        .map(|p| {
            let s = &p.stats;
            let is_self = p.puuid == me;
            let impact = impact::evaluate(std::slice::from_ref(m), &p.puuid, model, assets);
            let rating = impact.as_ref().map(|i| i.rating);
            if is_self {
                own_impact = impact;
            }
            ReportPlayer {
                name: (!hidden.contains(&p.puuid)).then(|| format!("{}#{}", p.name, p.tag)),
                agent: p.agent.as_ref().map(|a| a.id.to_ascii_lowercase()),
                side: if p.team_id == my_team { Side::Ally } else { Side::Enemy },
                is_self,
                kills: s.kills,
                deaths: s.deaths,
                assists: s.assists,
                acs: per_round(s.score),
                adr: per_round(s.damage.dealt),
                hs_pct: s.headshots as f32 * 100.0 / (s.headshots + s.bodyshots + s.legshots).max(1) as f32,
                impact: rating,
            }
        })
        .collect();
    players.sort_by(|a, b| (a.side == Side::Enemy).cmp(&(b.side == Side::Enemy)).then(b.acs.total_cmp(&a.acs)));

    Some(MatchReport {
        match_id: m.metadata.match_id.clone(),
        map: m.metadata.map.as_ref().map(|x| x.name.clone()).unwrap_or_default(),
        queue: m.metadata.queue.as_ref().and_then(|q| q.name.clone()).unwrap_or_default(),
        rounds_won,
        rounds_lost: rounds - rounds_won,
        impact: own_impact,
        players,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(rounds: usize) -> Arc<MatchDto> {
        let player = |id: &str, team: &str, score: i32| {
            format!(
                r#"{{"puuid":"{id}","name":"{id}","tag":"1","team_id":"{team}","agent":{{"id":"A","name":"Jett"}},
                    "stats":{{"score":{score},"kills":10,"deaths":5,"assists":2,"headshots":1,"bodyshots":3,
                              "legshots":0,"damage":{{"dealt":800,"received":1}}}}}}"#
            )
        };
        // Blue wins every round but the first.
        let round = |i: usize| format!(r#"{{"winning_team":"{}"}}"#, if i == 0 { "Red" } else { "Blue" });
        let json = format!(
            r#"{{"metadata":{{"match_id":"m","map":{{"id":"x","name":"Ascent"}},"queue":{{"id":"competitive","name":"Competitive"}}}},
                "players":[{},{},{}],"rounds":[{}]}}"#,
            player("enemy", "Red", 3000),
            player("me", "Blue", 1000),
            player("ghost", "Blue", 2000),
            (0..rounds).map(round).collect::<Vec<_>>().join(",")
        );
        Arc::new(serde_json::from_str(&json).unwrap())
    }

    #[test]
    fn scores_from_my_side_and_keeps_hidden_names_hidden() {
        let hidden = HashSet::from(["ghost".to_owned()]);
        let r = build(&sample(5), "me", &hidden, &WinModel::default(), None).unwrap();
        assert_eq!((r.rounds_won, r.rounds_lost, r.map.as_str(), r.queue.as_str()), (4, 1, "Ascent", "Competitive"));
        let names: Vec<_> = r.players.iter().map(|p| p.name.as_deref()).collect();
        assert_eq!(names, [None, Some("me#1"), Some("enemy#1")], "allies first, by score; hidden name withheld");
        let me = &r.players[1];
        assert!(me.is_self);
        assert_eq!((me.acs, me.adr, me.hs_pct), (200.0, 160.0, 25.0));
    }

    #[test]
    fn no_report_for_roundless_modes_or_strangers() {
        let (none, model) = (HashSet::new(), WinModel::default());
        assert!(build(&sample(1), "me", &none, &model, None).is_none());
        assert!(build(&sample(5), "someone", &none, &model, None).is_none());
    }
}
