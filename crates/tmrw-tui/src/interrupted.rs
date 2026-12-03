//! What the screen offers once a turn was interrupted: resume it, undo it, stop the background
//! tasks too, or type a new instruction. The letter of a choice is typed in the input, and Enter
//! on an input that holds only that letter takes the choice; anything longer is an instruction.

use tmrw_core::Interruption;

/// The choices left after an interruption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Choices {
    /// The turn changed files, which `u` puts back.
    undo: bool,
    /// Tasks still run in the background, which `s` stops.
    stop: bool,
}

/// What a key of the choices asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    Resume,
    Undo,
    Stop,
}

impl Choices {
    /// What `interruption` leaves to choose.
    pub(crate) fn of(interruption: &Interruption) -> Self {
        Self {
            undo: !interruption.edits().is_empty(),
            stop: interruption.background() > 0,
        }
    }

    pub(crate) fn undo(self) -> bool {
        self.undo
    }

    pub(crate) fn stop(self) -> bool {
        self.stop
    }

    /// Whether `key` offers a choice.
    pub(crate) fn offers(self, key: char) -> bool {
        let mut choices = self;
        choices.take(key).is_some()
    }

    /// The choice of key `key`, which it uses up: `None` for a key that offers nothing.
    pub(crate) fn take(&mut self, key: char) -> Option<Choice> {
        match key {
            'r' => Some(Choice::Resume),
            'u' if self.undo => {
                self.undo = false;
                Some(Choice::Undo)
            }
            's' if self.stop => {
                self.stop = false;
                Some(Choice::Stop)
            }
            _ => None,
        }
    }

    /// The tasks of the background were stopped: nothing left to stop.
    pub(crate) fn stopped(&mut self) {
        self.stop = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_key_offers_what_the_interruption_left_once() {
        let mut choices = Choices::of(&Interruption::new(vec!["a.rs".into()], 1, Vec::new(), 2));
        assert_eq!(choices.take('x'), None);
        assert_eq!(choices.take('u'), Some(Choice::Undo));
        assert_eq!(choices.take('u'), None, "undone already");
        assert_eq!(choices.take('s'), Some(Choice::Stop));
        assert_eq!(choices.take('r'), Some(Choice::Resume));
        let mut bare = Choices::of(&Interruption::default());
        assert_eq!((bare.take('u'), bare.take('s')), (None, None));
    }
}
