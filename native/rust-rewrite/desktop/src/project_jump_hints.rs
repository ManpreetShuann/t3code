//! Show saved-thread jump numbers only after a deliberate modifier hold.

pub(super) const DELAY_MS: u64 = 200;

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Change {
    Wait(u64),
    Cancel,
    None,
}

#[derive(Default)]
pub(super) struct Hold {
    generation: u64,
    holding: bool,
    visible: bool,
}

impl Hold {
    pub(super) fn set(&mut self, holding: bool) -> Change {
        if holding == self.holding {
            return Change::None;
        }
        self.holding = holding;
        self.generation = self.generation.wrapping_add(1);
        if holding {
            Change::Wait(self.generation)
        } else {
            self.visible = false;
            Change::Cancel
        }
    }

    pub(super) fn finish(&mut self, generation: u64) -> bool {
        if !self.holding || self.generation != generation || self.visible {
            return false;
        }
        self.visible = true;
        true
    }

    pub(super) fn visible(&self) -> bool {
        self.visible
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releasing_quickly_does_not_flash_and_an_old_timer_never_reveals_a_new_hold() {
        let mut hold = Hold::default();
        let Change::Wait(first) = hold.set(true) else {
            panic!("expected a timer");
        };
        assert!(!hold.visible());
        assert_eq!(hold.set(true), Change::None);
        assert_eq!(hold.set(false), Change::Cancel);
        assert!(!hold.finish(first));
        let Change::Wait(second) = hold.set(true) else {
            panic!("expected a new timer");
        };
        assert!(!hold.finish(first));
        assert!(!hold.visible());
        assert!(hold.finish(second));
        assert!(hold.visible());
        assert!(!hold.finish(second));
        assert_eq!(hold.set(false), Change::Cancel);
        assert!(!hold.visible());
    }
}
