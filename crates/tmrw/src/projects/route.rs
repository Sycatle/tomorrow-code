//! Where a new session runs (decision « Projets, groupes et hôtes », Routage): the host the person
//! chose, else the preferred host of the project or its group when it is online and has room,
//! else the online host with the most free places, this machine first at a tie.

use std::fmt;

use super::registry::LOCAL;

/// A machine a session may run on, as the last look found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// `local` for this machine, else the host as `ssh` names it.
    pub host: String,
    pub online: bool,
    /// Agent places left.
    pub free: usize,
}

impl Place {
    pub fn new(host: impl Into<String>, online: bool, free: usize) -> Self {
        Self {
            host: host.into(),
            online,
            free,
        }
    }

    fn takes(&self) -> bool {
        self.online && self.free > 0
    }
}

/// Why a session goes where it goes; shown beside the host before the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The person chose it.
    Chosen,
    /// The preferred host of the project or of its group.
    Preferred,
    /// The online host with the most free places.
    MostRoom,
}

impl Why {
    pub fn label(self) -> &'static str {
        match self {
            Self::Chosen => "chosen",
            Self::Preferred => "preferred host",
            Self::MostRoom => "most free places",
        }
    }
}

/// The host a session goes to, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub host: String,
    pub why: Why,
}

impl Route {
    pub fn is_local(&self) -> bool {
        self.host == LOCAL
    }
}

impl fmt::Display for Route {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.host, self.why.label())
    }
}

/// The router over `places`: this machine and the hosts of `remotes.json`.
pub struct Router<'a> {
    places: &'a [Place],
}

impl<'a> Router<'a> {
    pub fn new(places: &'a [Place]) -> Self {
        Self { places }
    }

    /// The host of a new session. A chosen host must be known and online; a full one still takes
    /// it, the session waits there for a place. A preferred host that is offline or full is
    /// passed over.
    pub fn route(&self, chosen: Option<&str>, preferred: Option<&str>) -> Result<Route, String> {
        if let Some(chosen) = chosen {
            return match self.place(chosen) {
                Some(place) if place.online => Ok(Route {
                    host: place.host.clone(),
                    why: Why::Chosen,
                }),
                Some(_) => Err(format!("{chosen} is offline")),
                None => Err(format!("{chosen} is not a host (tmrw remote add {chosen})")),
            };
        }
        if let Some(place) = preferred
            .and_then(|host| self.place(host))
            .filter(|place| place.takes())
        {
            return Ok(Route {
                host: place.host.clone(),
                why: Why::Preferred,
            });
        }
        // The most free places; this machine first at a tie, then the order of `remotes.json`.
        let best = self
            .places
            .iter()
            .filter(|place| place.online)
            .enumerate()
            .max_by_key(|(index, place)| (place.free, place.host == LOCAL, usize::MAX - index))
            .map(|(_, place)| place);
        let host = best.map_or(LOCAL, |place| place.host.as_str());
        Ok(Route {
            host: host.to_owned(),
            why: Why::MostRoom,
        })
    }

    fn place(&self, host: &str) -> Option<&Place> {
        let host = match host {
            "" => LOCAL,
            other => other,
        };
        self.places.iter().find(|place| place.host == host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places() -> Vec<Place> {
        vec![
            Place::new(LOCAL, true, 2),
            Place::new("big", true, 6),
            Place::new("down", false, 9),
            Place::new("full", true, 0),
        ]
    }

    #[test]
    fn the_preferred_host_wins_when_it_is_online_with_room() {
        let places = places();
        let router = Router::new(&places);
        let route = router.route(None, Some("full")).unwrap();
        assert_eq!((route.host.as_str(), route.why), ("big", Why::MostRoom));
        let route = router.route(None, Some("down")).unwrap();
        assert_eq!(route.host, "big");
        let route = router.route(None, Some(LOCAL)).unwrap();
        assert_eq!((route.host.as_str(), route.why), (LOCAL, Why::Preferred));
        assert_eq!(route.to_string(), "local (preferred host)");
    }

    #[test]
    fn the_most_free_places_win_and_this_machine_comes_first_at_a_tie() {
        let mut places = places();
        assert_eq!(Router::new(&places).route(None, None).unwrap().host, "big");
        places[0].free = 6;
        assert_eq!(Router::new(&places).route(None, None).unwrap().host, LOCAL);
        let alone = [Place::new(LOCAL, true, 0)];
        assert!(Router::new(&alone).route(None, None).unwrap().is_local());
    }

    #[test]
    fn a_chosen_host_must_be_known_and_online() {
        let places = places();
        let router = Router::new(&places);
        let route = router.route(Some("full"), Some("big")).unwrap();
        assert_eq!((route.host.as_str(), route.why), ("full", Why::Chosen));
        assert!(router.route(Some("down"), None).is_err());
        assert!(router.route(Some("nowhere"), None).is_err());
    }
}
