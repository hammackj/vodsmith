//! The [`LogParser`] adapter over Norrlog's parser (`norrlog-core`), which
//! reads both EverQuest (parser id `eq`) and EverQuest Legends (`eql`): one
//! [`EqParser`] per log, told which [`Game`] it is.
//!
//! What becomes a [`GameEvent`]:
//!
//! - an encounter (`EncounterTracker`, 12 s lull, zoning ends it) is a
//!   [`GameEventKind::Fight`] from its first to its last combat line, labelled
//!   `Fight: <main target>`;
//! - the logging character's own death is a [`GameEventKind::Death`]
//!   (`Died` / `Slain by <killer>`). Creatures dying are not events of their
//!   own, they are part of the fight, and only tracked bosses stand out:
//! - a boss kill (`LockoutTracker`, same participation rule as Norrlog's
//!   daemon) is `Custom("boss")`, with the difficulty tier in the label in
//!   games that have them (the game profile's `lockouts`, Legends only);
//! - `Event::LevelUp` is a [`GameEventKind::LevelUp`], loot a
//!   [`GameEventKind::Loot`] and a zone change a [`GameEventKind::Zone`].
//!
//! Everything else the parser understands (heals, spells, chat) is ignored
//! here. Log lines are never copied into events except the first line of a
//! fight or the one line of an instant event (the `raw` field).

use std::collections::VecDeque;
use std::path::Path;

pub use norrlog_core::game::Game;
use norrlog_core::{Actor, Encounter, EncounterTracker, Event, LockoutTracker, LogEntry, Parser};

use crate::gamelog::{GameEvent, GameEventKind, LogParser, LogTime, RawEvent};

/// Parser id of EverQuest.
pub const EQ_ID: &str = "eq";
/// Parser id of EverQuest Legends.
pub const EQL_ID: &str = "eql";

/// The game of a parser id (`eq`, `eql`); `None` for any other id.
pub fn game_for_id(id: &str) -> Option<Game> {
    match id {
        EQ_ID => Some(Game::EverQuest),
        EQL_ID => Some(Game::EverQuestLegends),
        _ => None,
    }
}

/// The parser id of a game. A game nobody could identify reads as Legends,
/// like Norrlog's own profile for it.
pub fn id_for_game(game: Game) -> &'static str {
    match game {
        Game::EverQuest => EQ_ID,
        Game::EverQuestLegends | Game::Unknown => EQL_ID,
    }
}

/// Game events from one EverQuest or EverQuest Legends log.
pub struct EqParser {
    id: &'static str,
    /// Whether boss kills have difficulty tiers (Norrlog's game profile).
    tiers: bool,
    parser: Parser,
    tracker: EncounterTracker,
    lockouts: LockoutTracker,
    /// Events completed but not yet handed out (one line can end a fight and
    /// be an instant itself).
    ready: VecDeque<GameEvent>,
    /// Id and first raw line of the encounter the tracker has open.
    open: Option<(u64, String)>,
}

impl EqParser {
    /// A parser for a log of `game`. `character` is the logging character
    /// (from the log file name); the parser needs it to tell "you" from
    /// everybody else.
    pub fn new(game: Game, character: &str) -> EqParser {
        EqParser {
            id: id_for_game(game),
            tiers: norrlog_core::profile::profile(game).lockouts,
            parser: Parser::new(character),
            tracker: EncounterTracker::new(character),
            lockouts: LockoutTracker::new(),
            ready: VecDeque::new(),
            open: None,
        }
    }

    fn fight(&mut self, enc: &Encounter, fallback_raw: &str) {
        let raw = match self.open.take() {
            Some((id, raw)) if id == enc.id => raw,
            _ => fallback_raw.to_string(),
        };
        // Nobody took part that Norrlog can name the fight after.
        let label = match enc.title().as_str() {
            "Unknown encounter" => "Fight".to_string(),
            title => format!("Fight: {title}"),
        };
        self.ready.push_back(GameEvent {
            kind: GameEventKind::Fight,
            start: LogTime(enc.start),
            end: Some(LogTime(enc.end)),
            label,
            raw,
        });
    }

    fn handle(&mut self, entry: &LogEntry) {
        let t = LogTime(entry.timestamp);
        let instant = |kind: GameEventKind, label: String| GameEvent {
            kind,
            start: t,
            end: None,
            label,
            raw: entry.raw.clone(),
        };
        match &entry.event {
            Event::Death { victim, killer } if victim.is_you() => {
                let label = match killer {
                    Some(Actor::Named(k)) => format!("Slain by {k}"),
                    _ => "Died".to_string(),
                };
                self.ready.push_back(instant(GameEventKind::Death, label));
            }
            Event::Death { victim, killer } => {
                // Credit is by participation, not the killing blow: a charmed
                // pet often lands it (Norrlog's rule, `feed::Context::fought`).
                let fought = self
                    .tracker
                    .current()
                    .and_then(|e| e.actors.get(&victim.key()))
                    .is_some_and(|s| s.damaged_by_you);
                if fought || killer.as_ref().is_some_and(|k| k.is_you()) {
                    let name = victim.display(self.parser.player());
                    let zone = self.tracker.current_zone().map(str::to_string);
                    if self
                        .lockouts
                        .on_kill(entry.timestamp, &name, zone.as_deref())
                        && let Some(k) = self.lockouts.kills().last()
                    {
                        let label = if self.tiers && k.difficulty > 0 {
                            format!("{} killed (difficulty {})", k.boss, k.difficulty)
                        } else {
                            format!("{} killed", k.boss)
                        };
                        self.ready
                            .push_back(instant(GameEventKind::Custom("boss".into()), label));
                    }
                }
            }
            Event::LevelUp { level } => self
                .ready
                .push_back(instant(GameEventKind::LevelUp, format!("Level {level}"))),
            Event::Loot { item, quantity, .. } => {
                let label = if *quantity > 1 {
                    format!("Looted {quantity} x {item}")
                } else {
                    format!("Looted {item}")
                };
                self.ready.push_back(instant(GameEventKind::Loot, label));
            }
            Event::ZoneChange { zone } => self
                .ready
                .push_back(instant(GameEventKind::Zone, zone.clone())),
            _ => {}
        }
        if let Some(enc) = self.tracker.push(entry) {
            self.fight(&enc, &entry.raw);
        }
        match self.tracker.current() {
            None => self.open = None,
            Some(c) if self.open.as_ref().is_none_or(|(id, _)| *id != c.id) => {
                self.open = Some((c.id, entry.raw.clone()));
            }
            Some(_) => {}
        }
    }
}

impl LogParser for EqParser {
    fn id(&self) -> &str {
        self.id
    }

    fn parse_line(&mut self, line: &str) -> Option<RawEvent> {
        if let Some(entry) = self.parser.parse_line(line.trim_end()) {
            self.handle(&entry);
        }
        self.ready.pop_front()
    }

    fn finish(&mut self) -> Vec<RawEvent> {
        if let Some(enc) = self.tracker.flush() {
            self.fight(&enc, "");
        }
        self.open = None;
        self.ready.drain(..).collect()
    }
}

/// The character and server of an `eqlog_<Character>_<server>.txt` path.
pub fn identity_from_log_path(path: &Path) -> Option<(String, String)> {
    let name = path.file_name()?.to_str()?;
    let rest = name.strip_prefix("eqlog_")?;
    let rest = rest.strip_suffix(".txt").unwrap_or(rest);
    let (character, server) = rest.split_once('_')?;
    (!character.is_empty()).then(|| (character.to_string(), server.to_string()))
}

/// The character of an `eqlog_<Character>_<server>.txt` path.
pub fn character_from_log_path(path: &Path) -> Option<String> {
    identity_from_log_path(path).map(|(c, _)| c)
}

/// Which parser a log belongs to, from its path: anything under a folder named
/// like "EverQuest Legends" (or "EverquestLegends") is `eql`, the rest `eq`.
pub fn detect_parser_id(path: &Path) -> &'static str {
    let legends = path.components().any(|c| {
        c.as_os_str().to_str().is_some_and(|s| {
            s.to_ascii_lowercase()
                .replace([' ', '_', '-'], "")
                .contains("legends")
        })
    });
    if legends { EQL_ID } else { EQ_ID }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamelog::parse_text;

    /// Synthetic lines in the shape of Norrlog's own test data (the Lord
    /// Nagafen loot test in `encounter.rs`, the level-up, zone and death lines
    /// in `parser.rs`), with timestamps in the log format of `feed.rs` tests.
    const NAGAFEN: &str = "\
[Mon Aug 03 16:47:50 2026] You have entered The Oasis of Marr.
[Mon Aug 03 16:47:52 2026] You slash Lord Nagafen for 10 points of damage.
[Mon Aug 03 16:47:53 2026] You have slain Lord Nagafen!
[Mon Aug 03 16:47:54 2026] You receive 12 platinum, 3 silver and 4 copper from the corpse.
[Mon Aug 03 16:47:55 2026] --You have looted a Cloak of Flames +3 from Lord Nagafen's corpse.--
[Mon Aug 03 16:48:30 2026] You have gained a level! Welcome to level 42!
[Mon Aug 03 16:49:00 2026] You have been slain by a lesser mummy!
";

    fn run(p: &mut dyn LogParser) -> Vec<GameEvent> {
        parse_text(p, NAGAFEN)
    }

    fn check(events: &[GameEvent]) {
        use GameEventKind::*;
        let got: Vec<(&GameEventKind, &str)> =
            events.iter().map(|e| (&e.kind, e.label.as_str())).collect();
        let boss = Custom("boss".into());
        // Sorted by start; the fight and the boss kill share their second.
        assert_eq!(got.len(), 6, "{events:#?}");
        assert_eq!(got[0], (&Zone, "The Oasis of Marr"));
        assert_eq!(got[1], (&Fight, "Fight: Lord Nagafen"));
        assert_eq!(got[2], (&boss, "Lord Nagafen killed"));
        assert_eq!(got[3], (&Loot, "Looted Cloak of Flames +3"));
        assert_eq!(got[4], (&LevelUp, "Level 42"));
        assert_eq!(got[5], (&Death, "Slain by a lesser mummy"));

        let fight = &events[1];
        assert_eq!(
            fight.end.unwrap().0 - fight.start.0,
            1,
            "52 s to the kill at 53 s"
        );
        assert!(
            fight.raw.contains("You slash Lord Nagafen"),
            "{}",
            fight.raw
        );
        assert!(events[0].end.is_none());
        assert_eq!(events[2].start.0 - events[0].start.0, 3);
    }

    #[test]
    fn eq_adapter_maps_events() {
        let mut p = EqParser::new(Game::EverQuest, "Testchar");
        assert_eq!(p.id(), "eq");
        check(&run(&mut p));
    }

    #[test]
    fn eql_adapter_maps_events() {
        let mut p = EqParser::new(Game::EverQuestLegends, "Testchar");
        assert_eq!(p.id(), "eql");
        check(&run(&mut p));
    }

    #[test]
    fn untracked_kills_are_part_of_the_fight_only() {
        let mut p = EqParser::new(Game::EverQuestLegends, "Testchar");
        let ev = parse_text(
            &mut p,
            "[Mon Aug 03 16:47:52 2026] You hit a dracoliche for 100 points of damage.\n\
             [Mon Aug 03 16:47:53 2026] You have slain a dracoliche!\n",
        );
        assert_eq!(ev.len(), 1, "{ev:#?}");
        assert_eq!(ev[0].kind, GameEventKind::Fight);
    }

    #[test]
    fn a_fight_that_only_hurt_you_is_named_after_the_attacker() {
        let mut p = EqParser::new(Game::EverQuest, "Testchar");
        let ev = parse_text(
            &mut p,
            "[Mon Aug 03 16:47:52 2026] A jeering gargoyle hits YOU for 20 points of damage.\n",
        );
        assert_eq!(ev.len(), 1, "{ev:#?}");
        assert_eq!(ev[0].label, "Fight: A jeering gargoyle");
    }

    /// Difficulty tiers (from the zone name) are a Legends thing; the same
    /// kill in EverQuest is labelled without one.
    #[test]
    fn boss_difficulty_only_in_games_with_tiers() {
        let log = "\
[Mon Aug 03 16:47:50 2026] You have entered Nagafen's Lair - Solo 3 (Fused).
[Mon Aug 03 16:47:52 2026] You slash Lord Nagafen for 10 points of damage.
[Mon Aug 03 16:47:53 2026] You have slain Lord Nagafen!
";
        let boss = |game| {
            parse_text(&mut EqParser::new(game, "Testchar"), log)
                .into_iter()
                .find(|e| e.kind == GameEventKind::Custom("boss".into()))
                .map(|e| e.label)
        };
        assert_eq!(
            boss(Game::EverQuestLegends).as_deref(),
            Some("Lord Nagafen killed (difficulty 3)")
        );
        assert_eq!(
            boss(Game::EverQuest).as_deref(),
            Some("Lord Nagafen killed")
        );
    }

    #[test]
    fn parser_ids_and_games() {
        assert_eq!(game_for_id("eq"), Some(Game::EverQuest));
        assert_eq!(game_for_id("eql"), Some(Game::EverQuestLegends));
        assert_eq!(game_for_id("wow"), None);
        assert_eq!(id_for_game(Game::Unknown), EQL_ID);
        assert_eq!(EqParser::new(Game::EverQuest, "Testchar").id(), EQ_ID);
    }

    #[test]
    fn the_open_fight_is_flushed_when_the_log_ends() {
        let mut p = EqParser::new(Game::EverQuest, "Testchar");
        let ev = parse_text(
            &mut p,
            "[Mon Aug 03 16:47:52 2026] You hit a dracoliche for 100 points of damage.\n",
        );
        assert_eq!(ev.len(), 1);
        assert!(ev[0].raw.contains("dracoliche"));
    }

    #[test]
    fn log_path_helpers() {
        let p = Path::new("/x/EverQuest Legends/Logs/eqlog_Testchar_freeport.txt");
        assert_eq!(character_from_log_path(p).as_deref(), Some("Testchar"));
        assert_eq!(
            identity_from_log_path(p),
            Some(("Testchar".into(), "freeport".into()))
        );
        assert_eq!(character_from_log_path(Path::new("notes.txt")), None);
        assert_eq!(detect_parser_id(p), "eql");
        assert_eq!(
            detect_parser_id(Path::new("/games/EverquestLegends/Logs/a.txt")),
            "eql"
        );
        assert_eq!(
            detect_parser_id(Path::new("/x/Installed Games/EverQuest/Logs/eqlog_A_b.txt")),
            "eq"
        );
    }
}
