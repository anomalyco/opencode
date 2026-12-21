//! Session pane widths and breakpoints.

pub const SESSION_SIDEBAR_WIDTH: u16 = 42;
pub const SESSION_TABS_COMPACT_WIDTH: i64 = 5;
pub const SESSION_TABS_COMPACT_BREAKPOINT: u16 = 12;
pub const SESSION_SIDEBAR_MAX_WIDTH: i64 = 72;
/// The narrowest the docked sidebar's sections still read at.
pub const SESSION_SIDEBAR_MIN_WIDTH: i64 = 36;
const SESSION_CONTENT_MIN_WIDTH: i64 = 44;
const SESSION_CONTENT_PREFERRED_WIDTH: i64 = 64;
/// A docked panel fits when the session keeps its preferred width beside a minimum-width pane.
pub const SESSION_PANEL_SPLIT_MIN_WIDTH: i64 = SESSION_CONTENT_PREFERRED_WIDTH + SESSION_CONTENT_MIN_WIDTH;

/// The rail's width in a `total`-column terminal: as wide as leaves the session its preferred width, and never
/// narrower than the compact rail, which stays even when the session gets less.
pub fn clamp_tabs_width(width: i64, total: i64) -> u16 {
    SESSION_TABS_COMPACT_WIDTH.max(width.min(SESSION_SIDEBAR_MAX_WIDTH).min(total - SESSION_CONTENT_PREFERRED_WIDTH))
        as u16
}

/// The sidebar's width beside `room` columns of session: as wide as leaves the session its preferred width, and never
/// narrower than its sections read at.
pub fn clamp_sidebar_width(width: i64, room: i64) -> u16 {
    SESSION_SIDEBAR_MIN_WIDTH.max(width.min(SESSION_SIDEBAR_MAX_WIDTH).min(room - SESSION_CONTENT_PREFERRED_WIDTH))
        as u16
}

pub fn clamp_pane_width(width: i64, total: i64) -> u16 {
    let half = (total / 2).max(1);
    24.min(half).max(width.min(half.max(total - SESSION_CONTENT_MIN_WIDTH))).max(0) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rail_stays_between_its_bounds_and_leaves_the_session_its_preferred_width() {
        let (min, max) = (SESSION_TABS_COMPACT_WIDTH, SESSION_SIDEBAR_MAX_WIDTH);
        for total in 20..=300 {
            for saved in 0..=120 {
                let shown = i64::from(clamp_tabs_width(saved, total));
                assert!((min..=max).contains(&shown), "{saved} in {total}: {shown}");
                if total >= min + SESSION_CONTENT_PREFERRED_WIDTH {
                    assert!(total - shown >= SESSION_CONTENT_PREFERRED_WIDTH, "{saved} in {total}: {shown}");
                }
                if (min..=max).contains(&saved) && total - saved >= SESSION_CONTENT_PREFERRED_WIDTH {
                    assert_eq!(shown, saved, "{saved} in {total}");
                }
            }
        }
    }

    #[test]
    fn the_sidebar_stays_between_its_bounds_and_leaves_the_session_its_preferred_width() {
        let (min, max) = (SESSION_SIDEBAR_MIN_WIDTH, SESSION_SIDEBAR_MAX_WIDTH);
        for room in 20..=300 {
            for saved in 0..=120 {
                let shown = i64::from(clamp_sidebar_width(saved, room));
                assert!((min..=max).contains(&shown), "{saved} in {room}: {shown}");
                if room >= min + SESSION_CONTENT_PREFERRED_WIDTH {
                    assert!(room - shown >= SESSION_CONTENT_PREFERRED_WIDTH, "{saved} in {room}: {shown}");
                }
                if (min..=max).contains(&saved) && room - saved >= SESSION_CONTENT_PREFERRED_WIDTH {
                    assert_eq!(shown, saved, "{saved} in {room}");
                }
            }
        }
    }
}
