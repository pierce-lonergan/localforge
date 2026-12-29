//! Keeps the window where somebody can reach it.

/// A rectangle in pixels. Screens left of or above the main one have negative positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

/// Windows counts an invisible edge as part of a window.
const EDGE: i64 = 24;

impl Area {
    fn has(&self, x: i64, y: i64) -> bool {
        (self.x..self.x + self.width).contains(&x) && (self.y - EDGE..=self.y + self.height + EDGE).contains(&y)
    }

    /// How much of `other` lies in here.
    fn shared(&self, other: &Area) -> i64 {
        let part = |a: i64, a_len: i64, b: i64, b_len: i64| ((a + a_len).min(b + b_len) - a.max(b)).max(0);
        part(self.x, self.width, other.x, other.width) * part(self.y, self.height, other.y, other.height)
    }
}

/// Where a window has to go if its title or its lower edge is on none of the screens, for
/// example because the screen it was on is gone. The main screen comes first in `screens`.
pub fn fitted(window: Area, screens: &[Area]) -> Option<Area> {
    let middle = window.x + window.width / 2;
    let seen = |y: i64| screens.iter().any(|s| s.has(middle, y));
    if seen(window.y) && seen(window.y + window.height) {
        return None;
    }
    // The first of the best ones.
    let screen = screens.iter().rev().max_by_key(|s| s.shared(&window))?;
    let (width, height) = (window.width.min(screen.width), window.height.min(screen.height));
    let x = window.x.clamp(screen.x, screen.x + screen.width - width);
    let y = window.y.clamp(screen.y, screen.y + screen.height - height);
    Some(Area { x, y, width, height })
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn area(x: i64, y: i64, width: i64, height: i64) -> Area {
        Area { x, y, width, height }
    }

    #[test]
    fn a_window_that_can_be_reached_stays() {
        let screens = [area(0, 0, 1920, 1032), area(-2560, -300, 2560, 1392)];
        for window in [
            area(300, 100, 1200, 800),
            // Half of the screen, with the invisible edge on three sides.
            area(-8, 0, 976, 1040),
            // On the other screen, and across both.
            area(-2000, -300, 1200, 800),
            area(-900, 50, 1400, 800),
        ] {
            assert_eq!(fitted(window, &screens), None, "{window:?}");
        }
        assert_eq!(fitted(area(5000, 0, 10, 10), &[]), None);
    }

    #[test]
    fn a_window_of_a_screen_that_is_gone_comes_back() {
        let laptop = [area(0, 0, 1920, 1032)];
        for (window, want) in [
            // From a large screen, so the line to write on would be below the edge.
            (area(370, 126, 3000, 1800), area(0, 0, 1920, 1032)),
            (area(100, 500, 1200, 800), area(100, 232, 1200, 800)),
            // From a screen above, with only its lower corners on this one.
            (area(200, -900, 1200, 1000), area(200, 0, 1200, 1000)),
            (area(-2000, 10, 1200, 800), area(0, 10, 1200, 800)),
        ] {
            assert_eq!(fitted(window, &laptop), Some(want));
            assert_eq!(fitted(want, &laptop), None);
        }
    }
}
