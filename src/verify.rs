//! How closely a desktop matches a session, as a number.

use crate::hyprctl::{HyprClient, HyprMonitor};
use crate::matching;
use crate::session::{Session, SessionClient};
use serde::Serialize;

/// Off by this many pixels is not off: gaps and borders round.
const SLACK: i32 = 4;

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Fidelity {
    /// 0 to 100: of everything that was to come back, how much did.
    pub score: u32,
    pub windows: usize,
    pub open: usize,
    pub on_workspace: usize,
    pub on_monitor: usize,
    /// Tiled or floating, pinned, fullscreen: as saved.
    pub in_state: usize,
    /// Where and as large as saved.
    pub in_place: usize,
    /// What is off, by class and nothing more private.
    pub differences: Vec<String>,
}

pub fn compare(session: &Session, live: &[HyprClient], monitors: &[HyprMonitor]) -> Fidelity {
    let live = crate::context::within_scope(session, live);
    let live: Vec<&HyprClient> = live.into_iter().filter(|w| w.is_restorable()).collect();
    let saved: Vec<&SessionClient> = session.clients.iter().collect();
    let mut found: Vec<Option<&HyprClient>> = vec![None; saved.len()];
    for (pair, window) in matching::pair_all(&saved, &live).into_iter().zip(&live) {
        if let Some((i, _)) = pair {
            found[i] = Some(window);
        }
    }
    let mut f = Fidelity {
        windows: saved.len(),
        ..Default::default()
    };
    for (client, window) in saved.iter().zip(found) {
        let class = &client.class;
        let Some(w) = window else {
            f.differences.push(format!("{class} is not open"));
            continue;
        };
        f.open += 1;
        let monitor = monitors
            .iter()
            .find(|m| m.id == w.monitor)
            .map_or("?", |m| m.name.as_str());
        let near =
            |a: [i32; 2], b: [i32; 2]| (a[0] - b[0]).abs() <= SLACK && (a[1] - b[1]).abs() <= SLACK;
        for (count, as_saved, what) in [
            (
                &mut f.on_workspace,
                client.workspace.same(&w.workspace),
                format!(
                    "is on workspace {}, not {}",
                    w.workspace.selector(),
                    client.workspace.selector()
                ),
            ),
            (
                &mut f.on_monitor,
                client.monitor == monitor,
                format!("is on {monitor}, not {}", client.monitor),
            ),
            (
                &mut f.in_state,
                (client.floating, client.pinned, client.fullscreen)
                    == (w.floating, w.pinned, w.fullscreen),
                "is not tiled, floating, pinned or fullscreen as it was".to_string(),
            ),
            (
                &mut f.in_place,
                near(client.at, w.at) && near(client.size, w.size),
                format!(
                    "is {}x{} at {},{}, not {}x{} at {},{}",
                    w.size[0],
                    w.size[1],
                    w.at[0],
                    w.at[1],
                    client.size[0],
                    client.size[1],
                    client.at[0],
                    client.at[1]
                ),
            ),
        ] {
            if as_saved {
                *count += 1;
            } else {
                f.differences.push(format!("{class} {what}"));
            }
        }
    }
    let got = f.open + f.on_workspace + f.on_monitor + f.in_state + f.in_place;
    // Down, not to the nearest: 100 means everything.
    f.score = (got * 100).checked_div(f.windows * 5).unwrap_or(100) as u32;
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::testing::session_with;
    use crate::topology::tests::monitors;

    #[test]
    fn only_a_perfect_match_scores_a_hundred() {
        let laptop = monitors("laptop");
        let mut s = session_with("latest", &["foot", "code"]);
        for c in &mut s.clients {
            c.monitor = "eDP-1".into();
        }
        let mut live = crate::diff::as_desktop(&s);
        for w in &mut live {
            w.monitor = laptop[0].id;
        }
        assert_eq!(compare(&s, &live, &laptop).score, 100);
        live[0].at[0] += SLACK;
        assert_eq!(compare(&s, &live, &laptop).score, 100, "rounding");
        live[0].at[0] += 100;
        let f = compare(&s, &live, &laptop);
        assert_eq!((f.score, f.in_place, f.differences.len()), (90, 1, 1));
        let f = compare(&s, &live[1..], &laptop);
        assert_eq!((f.score, f.open), (50, 1));
        assert_eq!(f.differences, ["foot is not open"]);
    }

    #[test]
    fn an_empty_session_is_matched_by_anything() {
        assert_eq!(compare(&session_with("latest", &[]), &[], &[]).score, 100);
    }
}
