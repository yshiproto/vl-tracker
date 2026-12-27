//! Types shared between the background worker and the UI thread.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::mpsc;

use eframe::egui;

use crate::val_assets::Assets;

/// Coarse client state shown in the top bar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    WaitingForClient,
    InMenu,
    AgentSelect,
    /// Match loaded, loading screen still up (no round started yet).
    Loading,
    LiveMatch,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Ally,
    Enemy,
}

/// One player slot in the current lobby, as reported by Riot's GLZ servers.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Slot {
    pub puuid: String,
    pub side: Side,
    /// Lowercase agent UUID; `None` before a pick is hovered.
    pub agent: Option<String>,
    pub locked: bool,
    /// Player enabled "Hide my name". We never resolve or look up hidden players.
    pub hidden: bool,
    pub is_self: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Roster {
    pub match_id: String,
    /// Deathmatch-style lobby with no two-team split.
    pub ffa: bool,
    /// Asset path of the map, e.g. "/Game/Maps/Ascent/Ascent" (see `Assets::map_name`).
    pub map: String,
    pub slots: Vec<Slot>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rank {
    /// Competitive tier index (0 = unranked) matching valorant-api `tiers[].tier`.
    pub tier: u32,
    pub rr: u32,
}

/// Final and peak rank in one act. Tiers are in that act's own table numbering;
/// convert with `Assets::normalize_tier` before comparing or displaying.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ActRank {
    /// Lowercase act UUID.
    pub act: String,
    pub tier: u32,
    /// Highest tier a win was recorded at during the act.
    pub peak_tier: u32,
    pub wins: u32,
    pub games: u32,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RankProfile {
    pub current: Rank,
    pub acts: Vec<ActRank>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Stats {
    pub kd: f32,
    pub hs_pct: f32,
    pub matches: u32,
    pub wins: u32,
    pub losses: u32,
    /// Average combat score per round.
    pub acs: f32,
    /// Average damage per round.
    pub adr: f32,
    /// The matches behind these numbers, newest first. Longer than `matches` for the local player.
    pub history: Arc<[MatchSummary]>,
}

/// One finished competitive match from a player's history.
#[derive(Clone, PartialEq, Debug)]
pub struct MatchSummary {
    pub id: String,
    /// Display name, e.g. "Ascent".
    pub map: String,
    /// Lowercase agent UUID.
    pub agent: String,
    /// Start date, "2026-07-10".
    pub date: String,
    pub rounds_won: u32,
    pub rounds_lost: u32,
    pub kills: u32,
    pub deaths: u32,
    pub assists: u32,
    pub acs: f32,
    pub hs_pct: f32,
}

/// Everyone's performance in the match that just ended.
#[derive(Clone, PartialEq, Debug)]
pub struct MatchReport {
    pub match_id: String,
    pub map: String,
    /// e.g. "Competitive".
    pub queue: String,
    pub rounds_won: u32,
    pub rounds_lost: u32,
    /// The local player's own breakdown for this match.
    pub impact: Option<Impact>,
    /// Allies first, then by combat score.
    pub players: Vec<ReportPlayer>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct ReportPlayer {
    /// `None` for players who hid their name in the match.
    pub name: Option<String>,
    /// Lowercase agent UUID.
    pub agent: Option<String>,
    pub side: Side,
    pub is_self: bool,
    pub kills: u32,
    pub deaths: u32,
    pub assists: u32,
    pub acs: f32,
    pub adr: f32,
    pub hs_pct: f32,
    /// Impact rating over this match alone.
    pub impact: Option<f32>,
}

/// Contribution to winning rounds over a player's recent competitive matches. The rating is a
/// round-swing (win-probability-added) score in the style of HLTV Rating 3.0; the remaining
/// fields break it down by situation and role.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Impact {
    /// 1.00 = no measured advantage; +0.15 = +0.03 observed WPA per round after shrinkage.
    pub rating: f32,
    /// Round-win probability added per round, shrunk toward 0 for small samples (0.023 = +2.3%).
    pub wpa_per_round: f32,
    /// 0–1: how much of the rating is the player's own data rather than shrinkage toward
    /// break-even. Rises with rounds and falls with round-to-round noise.
    pub reliability: f32,
    /// Standard deviation of per-match WPA/round: low = steady, high = streaky.
    pub consistency_sd: f32,
    /// Average competitive tier of opponents faced (current table), 0 if unknown.
    pub opponent_tier: f32,
    /// Tiers of the player's own rank above the opponents' (negative = punching up).
    pub tier_gap: f32,
    /// Rounds played on attack / defence and WPA per round on each.
    pub attack_rounds: u32,
    pub defence_rounds: u32,
    pub attack_wpa: f32,
    pub defence_wpa: f32,
    pub rounds: u32,
    pub matches: u32,
    /// `matches` is the player's whole fetched competitive history; true when nothing further
    /// back is known to exist. The act scope is then complete even if it covers few games.
    pub history_complete: bool,
    /// Most-played agent in the sample (lowercase UUID).
    pub main_agent: Option<String>,
    pub kills: u32,
    pub deaths: u32,
    pub opening_wins: u32,
    pub opening_losses: u32,
    /// Share of rounds with a kill, assist, survival, or traded death.
    pub kast: f32,
    pub clutches: u32,
    pub clutches_won: u32,
    /// Non-opening kills that swung the round by 25+ points.
    pub impact_frags: u32,
    /// Kills that moved round-win probability by under 3 points (exit frags, eco kills, …).
    pub low_impact_kills: u32,

    /// Trade kills within 2 s of the teammate's death, and within 2–5 s.
    pub trades_fast: u32,
    pub trades_late: u32,
    pub deaths_traded: u32,
    /// A nearby teammate died and their killer survived the next 5 s while this player was alive.
    pub missed_refrags: u32,

    /// Assists on players this player never damaged that round (flashes, debuffs, …).
    pub util_assists: u32,
    pub ability_kills: u32,
    pub casts_per_round: f32,
    /// Same agent's average across all matches the app has seen.
    pub agent_casts_per_round: Option<f32>,

    /// Attacking side's first fight inside a site area before the plant, won or lost by this player.
    pub entry_wins: u32,
    pub entry_losses: u32,
    /// Most common callout of entry kills, e.g. "A Main".
    pub entry_spot: Option<String>,

    /// Attack rounds where the player's own fight (or the plant) happened far from every teammate.
    pub lurk_rounds: u32,
    /// Average round swing in those rounds.
    pub lurk_swing: f32,
    /// Isolated kills after the round was already decided.
    pub lurk_late_kills: u32,
    pub lurk_deaths_untraded: u32,

    /// Most recent rounds first, from the latest two matches.
    pub recent_rounds: Vec<RoundSwing>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct RoundSwing {
    /// This player's round-win probability added in the round.
    pub swing: f32,
    pub won: bool,
    pub kills: u8,
    pub died: bool,
    pub planted: bool,
    pub defused: bool,
    /// First round of a match (draw a separator before it).
    pub match_start: bool,
}

/// Per-field load state so each cell renders independently.
#[derive(Clone, PartialEq, Debug, Default)]
pub enum Fetch<T> {
    #[default]
    Pending,
    Ready(T),
    Unavailable(String),
}

impl<T> From<Result<T, Error>> for Fetch<T> {
    fn from(r: Result<T, Error>) -> Self {
        match r {
            Ok(v) => Fetch::Ready(v),
            Err(e) => Fetch::Unavailable(e.to_string()),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum IconKey {
    Agent(String),
    Rank(u32),
}

/// Worker → UI.
pub enum Event {
    Status(Status),
    Assets(Arc<Assets>),
    Roster(Option<Roster>),
    Name { puuid: String, riot_id: String },
    Rank { puuid: String, rank: Fetch<RankProfile> },
    Stats { puuid: String, stats: Fetch<Stats> },
    /// Players who queued with `puuid` in their recent matches, and how often.
    PartyMates { puuid: String, mates: HashMap<String, u32> },
    /// The logged-in player.
    Me(String),
    /// Rank rating gained or lost per match ID, for the logged-in player.
    RrChanges(HashMap<String, i32>),
    Report(Arc<MatchReport>),
    /// `depth` is the deepest level the impact covers so far.
    Impact { puuid: String, depth: Depth, impact: Fetch<Impact> },
    /// Fetch progress for a player's deep stats.
    ImpactProgress { puuid: String, progress: Progress },
    Icon { key: IconKey, image: egui::ColorImage },
    LookupResolved { query: String, puuid: String },
    LookupFailed { query: String, reason: String },
    Notice(Option<String>),
    /// HenrikDev quota: requests left in the window and seconds until it resets.
    Quota { remaining: u32, reset_secs: u32 },
}

/// How many matches the impact rating covers.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum Depth {
    #[default]
    Last10,
    Last20,
    /// Every competitive match of the current act.
    Act,
}

impl Depth {
    pub fn label(self) -> &'static str {
        match self {
            Depth::Last10 => "Last 10",
            Depth::Last20 => "Last 20",
            Depth::Act => "This act",
        }
    }

    /// The combo-box wording: the act target is a safety cap on an unbounded fetch.
    pub fn selector_label(self) -> &'static str {
        match self {
            Depth::Act => "This act (max 300)",
            d => d.label(),
        }
    }

    /// Rating scope label; `history_complete` narrows "This act" to the matches actually
    /// played in it, distinguishing an act regular from a smurf with three games.
    pub fn scope(self, matches: u32, history_complete: bool) -> String {
        match self {
            Depth::Last10 => format!("Last {matches}"),
            Depth::Last20 => format!("Last {matches}"),
            Depth::Act if history_complete => format!("Act · all {matches}"),
            Depth::Act => format!("Act · {matches}+"),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Progress {
    /// Fetching page `page` toward `target`; `have` matches so far.
    Fetching { have: u32, target: Depth },
    /// Waiting for the HenrikDev window to reset.
    RateLimited { have: u32, target: Depth, resume_secs: u32 },
    Done,
}

/// UI → worker.
pub enum Command {
    SetApiKey(String),
    Lookup(String),
    LoadIcon(IconKey),
    /// How deep to fetch for everyone in the lobby.
    SetDepth(Depth),
}

/// Sends events to the UI and wakes it. The only source of repaints besides user input.
#[derive(Clone)]
pub struct UiSink {
    tx: mpsc::Sender<Event>,
    ctx: egui::Context,
}

impl UiSink {
    pub fn new(tx: mpsc::Sender<Event>, ctx: egui::Context) -> Self {
        Self { tx, ctx }
    }

    pub fn send(&self, event: Event) {
        if self.tx.send(event).is_ok() {
            self.ctx.request_repaint();
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Http(reqwest::Error),
    Status(reqwest::StatusCode),
    NotFound,
    RateLimited,
    NoApiKey,
    InvalidApiKey,
    Io(std::io::Error),
    Image(image::ImageError),
    Missing(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Http(e) if e.is_decode() => write!(f, "unexpected response format"),
            Error::Http(e) if e.is_connect() => write!(f, "connection failed"),
            Error::Http(e) if e.is_timeout() => write!(f, "request timed out"),
            Error::Http(e) => write!(f, "network error: {e}"),
            Error::Status(s) => write!(f, "HTTP {}", s.as_u16()),
            Error::NotFound => write!(f, "no data"),
            Error::RateLimited => write!(f, "rate limited"),
            Error::NoApiKey => write!(f, "no HenrikDev API key"),
            Error::InvalidApiKey => write!(f, "HenrikDev API key rejected"),
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Image(e) => write!(f, "image error: {e}"),
            Error::Missing(what) => write!(f, "missing {what}"),
        }
    }
}

impl Error {
    /// Worth retrying later (network, server, quota) as opposed to a definitive answer.
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Http(_) | Error::RateLimited => true,
            Error::Status(s) => s.is_server_error() || *s == reqwest::StatusCode::REQUEST_TIMEOUT,
            _ => false,
        }
    }
}

impl std::error::Error for Error {}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        Error::Http(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<image::ImageError> for Error {
    fn from(e: image::ImageError) -> Self {
        Error::Image(e)
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
