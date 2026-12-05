//! Width and input rules for the fixture chat's docked Files pane.

const DOCK_BREAKPOINT: f32 = 960.;
const CHAT_RESERVE: f32 = 256.;
const MIN: f32 = 160.;
const MAX: f32 = 560.;
const STEP: f32 = 16.;
pub const DEFAULT: f32 = 340.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    max: f32,
}

impl Bounds {
    pub fn for_viewport(viewport: f32, sidebar: f32) -> Option<Self> {
        if !viewport.is_finite() || viewport < DOCK_BREAKPOINT {
            return None;
        }
        let available = viewport - sidebar - CHAT_RESERVE;
        (available >= MIN).then_some(Self {
            max: available.min(MAX),
        })
    }

    pub fn clamp(self, preferred: f32) -> f32 {
        preferred.clamp(MIN, self.max)
    }

    pub fn for_key(self, key: &str, current: f32) -> Option<f32> {
        let current = self.clamp(current);
        Some(match key {
            "left" => self.clamp(current + STEP),
            "right" => self.clamp(current - STEP),
            "home" => MIN,
            "end" => self.max,
            _ => return None,
        })
    }

    pub fn for_pointer(self, viewport: f32, pointer_x: f32, start_offset: f32) -> Option<f32> {
        let preferred = viewport - pointer_x + start_offset;
        preferred.is_finite().then(|| self.clamp(preferred))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_has_no_resize_bounds_and_dock_keeps_a_chat_reserve() {
        assert_eq!(Bounds::for_viewport(959., 0.), None);
        assert_eq!(Bounds::for_viewport(f32::INFINITY, 0.), None);
        assert_eq!(Bounds::for_viewport(960., 600.), None);
        let dock = Bounds::for_viewport(960., 256.).unwrap();
        assert_eq!(dock.clamp(DEFAULT), 340.);
        assert_eq!(dock.clamp(MAX), 448.);
        assert_eq!(Bounds::for_viewport(960., 0.).unwrap().clamp(MAX), MAX);
    }

    #[test]
    fn keyboard_steps_away_from_the_left_edge_and_jumps_to_limits() {
        let dock = Bounds::for_viewport(960., 256.).unwrap();
        assert_eq!(dock.for_key("left", DEFAULT), Some(356.));
        assert_eq!(dock.for_key("right", DEFAULT), Some(324.));
        assert_eq!(dock.for_key("left", MAX), Some(448.));
        assert_eq!(dock.for_key("right", MAX), Some(432.));
        assert_eq!(dock.for_key("home", MAX), Some(MIN));
        assert_eq!(dock.for_key("end", MIN), Some(448.));
        assert_eq!(dock.for_key("up", MAX), None);
    }

    #[test]
    fn drag_retains_its_grab_offset_and_cannot_encroach_on_chat() {
        let dock = Bounds::for_viewport(960., 256.).unwrap();
        assert_eq!(dock.for_pointer(960., 623., 3.), Some(DEFAULT));
        assert_eq!(dock.for_pointer(960., 590., 3.), Some(373.));
        assert_eq!(dock.for_pointer(960., 0., 3.), Some(448.));
        assert_eq!(dock.for_pointer(960., 960., 3.), Some(MIN));
        assert_eq!(dock.for_pointer(960., f32::NAN, 3.), None);
    }
}
