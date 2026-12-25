//! Which of the things that were found a set is made from, as long as nobody says otherwise.

use std::cmp::Reverse;
use std::path::PathBuf;

use crate::graphics::Loose;
use crate::look::{Found, FoundSet, best_packs};
use crate::pieces::{Films, Game, Packs, Pieces};

/// What the person chose with their own hand. The search leaves it alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ByHand {
    pub game: bool,
    pub packs: bool,
    pub films: bool,
    pub graphics: bool,
    /// Whether a finished set is used.
    pub set: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    /// `graphics` are packed ones.
    pub pieces: Pieces,
    /// Graphics programs that have to be packed first.
    pub loose: Option<Loose>,
    /// A finished set that is used as it is, instead of the pieces.
    pub set: Option<FoundSet>,
    pub by_hand: ByHand,
}

pub fn games(found: &[Found]) -> impl Iterator<Item = &Game> {
    found.iter().filter_map(|f| match f {
        Found::Game(game) => Some(game),
        _ => None,
    })
}

pub fn packs(found: &[Found]) -> impl Iterator<Item = &Packs> {
    found.iter().filter_map(|f| match f {
        Found::Packs(packs) => Some(packs),
        _ => None,
    })
}

pub fn films(found: &[Found]) -> impl Iterator<Item = (&PathBuf, &Films)> {
    found.iter().filter_map(|f| match f {
        Found::Films(path, films) => Some((path, films)),
        _ => None,
    })
}

pub fn packed_graphics(found: &[Found]) -> impl Iterator<Item = (&PathBuf, usize)> {
    found.iter().filter_map(|f| match f {
        Found::Graphics(folder, count) => Some((folder, *count)),
        _ => None,
    })
}

pub fn loose_graphics(found: &[Found]) -> impl Iterator<Item = &Loose> {
    found.iter().filter_map(|f| match f {
        Found::Loose(loose) => Some(loose),
        _ => None,
    })
}

pub fn sets(found: &[Found]) -> impl Iterator<Item = &FoundSet> {
    found.iter().filter_map(|f| match f {
        Found::Set(set) => Some(set),
        _ => None,
    })
}

impl Choice {
    /// The person's iPhone has the graphics programs already. Nothing else can be left out of a set.
    pub fn without_graphics(&mut self) {
        (self.pieces.graphics, self.loose) = (None, None);
        self.by_hand.graphics = true;
    }

    /// Chooses among `found`. `archives`: those of the game that is chosen.
    pub fn decide(&mut self, found: &[Found], archives: impl Fn(&PathBuf) -> Vec<String>) {
        let by_hand = self.by_hand;
        if !by_hand.game {
            // The first right one; without one the first at all, so that the page can say what is wrong with it.
            let best = games(found).find(|g| g.is_right());
            let best = best.or_else(|| games(found).next());
            self.pieces.game = best.map(|g| g.folder.clone());
        }
        if !by_hand.packs {
            let all: Vec<Packs> = packs(found).cloned().collect();
            let archives = self.pieces.game.as_ref().map(archives).unwrap_or_default();
            self.pieces.packs = best_packs(&all, &archives);
        }
        if !by_hand.films {
            let best = films(found).max_by_key(|(_, f)| (f.count, f.version, f.changed));
            self.pieces.films = best.map(|(path, _)| path.clone());
        }
        if !by_hand.graphics {
            let packed = packed_graphics(found).max_by_key(|(_, count)| *count);
            let loose = loose_graphics(found).max_by_key(|l| (l.count, l.newest));
            self.pieces.graphics = packed.map(|(folder, _)| folder.clone());
            self.loose = loose.filter(|_| packed.is_none()).cloned();
        }
        if !by_hand.set {
            // A finished set saves most of the work, unless something it is made from is newer than it.
            let chosen = packs(found).filter(|p| self.pieces.packs.contains(&p.folder));
            let packs = chosen.map(Packs::finished).max().unwrap_or(0);
            let film = films(found).filter(|(path, _)| self.pieces.films.as_ref() == Some(path));
            let newest = film.map(|(_, f)| f.changed).max().unwrap_or(0).max(packs);
            let best = sets(found).min_by_key(|s| Reverse(s.changed));
            self.set = best.filter(|s| s.changed >= newest).cloned();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn game(folder: &str, right: bool) -> Found {
        Found::Game(Game {
            folder: folder.into(),
            program: "game.exe".into(),
            wrong: (!right).then(|| "another version".into()),
            missing: Vec::new(),
        })
    }

    fn film_file(path: &str, count: u32, changed: u64) -> Found {
        let films = Films {
            count,
            version: 2,
            bytes: 1,
            changed,
        };
        Found::Films(path.into(), films)
    }

    fn set(folder: &str, changed: u64) -> Found {
        Found::Set(FoundSet {
            folder: folder.into(),
            made: String::new(),
            changed,
            files: 1,
            bytes: 1,
        })
    }

    fn loose(folder: &str, count: usize) -> Loose {
        Loose {
            folder: folder.into(),
            translations: None,
            count,
            bytes: 1,
            newest: 1,
        }
    }

    fn decide(found: &[Found]) -> Choice {
        let mut out = Choice::default();
        out.decide(found, |_| Vec::new());
        out
    }

    #[test]
    fn the_right_game_and_the_most_of_everything_is_chosen() {
        let found = [
            game("old", false),
            game("right", true),
            film_file("few", 3, 9),
            film_file("many", 791, 1),
            Found::Loose(loose("a", 5)),
            Found::Loose(loose("b", 7)),
        ];
        let choice = decide(&found);
        assert_eq!(choice.pieces.game.as_deref(), Some(Path::new("right")));
        assert_eq!(choice.pieces.films.as_deref(), Some(Path::new("many")));
        assert_eq!(
            (choice.pieces.graphics, choice.loose),
            (None, Some(loose("b", 7)))
        );
        // With a wrong one alone the page can say what is wrong with it.
        assert!(decide(&found[..1]).pieces.game.is_some());
        // Packed graphics programs need no packing.
        let packed = [
            Found::Graphics("packed".into(), 5),
            Found::Loose(loose("b", 7)),
        ];
        let choice = decide(&packed);
        assert_eq!(
            (choice.pieces.graphics, choice.loose),
            (Some("packed".into()), None)
        );
    }

    #[test]
    fn a_finished_set_is_used_until_something_in_it_is_newer() {
        let found = [set("one", 10), set("two", 20), film_file("films", 3, 15)];
        assert_eq!(decide(&found).set.unwrap().folder, Path::new("two"));
        let newer = [set("one", 10), film_file("films", 3, 15)];
        assert_eq!(decide(&newer).set, None);
    }

    #[test]
    fn what_was_chosen_by_hand_stays() {
        let mut choice = Choice::default();
        choice.pieces.films = Some("mine".into());
        choice.by_hand.films = true;
        choice.by_hand.set = true;
        let found = [
            set("one", 90),
            film_file("films", 3, 15),
            game("right", true),
        ];
        choice.decide(&found, |_| Vec::new());
        assert_eq!(choice.pieces.films, Some("mine".into()));
        assert_eq!(choice.set, None);
        assert!(choice.pieces.game.is_some());
    }
}
