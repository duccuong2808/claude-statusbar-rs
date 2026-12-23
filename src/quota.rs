//! Account-wide freshest 5h/7d reading shared by every open Claude Code window
//! (simplified port of predict.reconcile_account / rate_latest.json).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

use crate::atomic_file;
use crate::format::{FIVE_HOUR_S, SEVEN_DAY_S};

/// How long past `resets_at` a reading is still believed (clock skew / late refresh).
const ROLLOVER_GRACE_S: f64 = 60.0;

/// How many points lower a newer reading must be to count as a real drop (a plan change, a
/// limit reset by Anthropic). Smaller gaps are responses that overlapped in time.
const MIN_DROP_PCT: f64 = 3.0;

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct Reading {
    pub used_pct: f64,
    pub resets_at: f64,
    pub observed_at: f64,
    /// When the percentage last dropped inside this window. Higher readings from before then
    /// are out of date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lowered_at: Option<f64>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct Store {
    pub five_hour: Option<Reading>,
    pub seven_day: Option<Reading>,
}

pub fn store_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join("rate_latest.json")
}

fn live(r: &Reading, now: f64) -> bool {
    r.resets_at > now - ROLLOVER_GRACE_S
}

fn plausible(r: &Reading, now: f64, window_len: f64) -> bool {
    live(r, now) && r.resets_at <= now + window_len + 86400.0
}

/// Merge rule for one window: drop anything rolled over or implausible; a later `resets_at`
/// replaces; an earlier one is ignored. Within one window usage normally only grows, so the higher
/// percentage wins, except that a clearly lower reading from a later API response replaces the
/// stored one, and idle sessions still sending what they saw before that drop cannot undo it.
///
/// `responded_at` is when the incoming reading's API response arrived; without it a reading can
/// raise the percentage but never lower it.
pub fn merge(
    stored: Option<Reading>,
    incoming: Option<Reading>,
    responded_at: Option<f64>,
    now: f64,
    window_len: f64,
) -> Option<Reading> {
    let stored = stored.filter(|r| plausible(r, now, window_len));
    let incoming = incoming.filter(|r| plausible(r, now, window_len));
    match (stored, incoming) {
        (None, i) => i,
        (s, None) => s,
        (Some(s), Some(i)) => {
            if i.resets_at > s.resets_at {
                Some(i)
            } else if i.resets_at < s.resets_at {
                Some(s)
            } else if responded_at.is_some_and(|t| t > s.observed_at)
                && i.used_pct + MIN_DROP_PCT <= s.used_pct
            {
                Some(Reading {
                    lowered_at: responded_at,
                    ..i
                })
            } else if i.used_pct > s.used_pct
                && !matches!((responded_at, s.lowered_at), (Some(t), Some(l)) if t < l)
            {
                Some(Reading {
                    lowered_at: s.lowered_at,
                    ..i
                })
            } else {
                Some(s)
            }
        }
    }
}

fn load(path: &Path) -> Store {
    fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save(path: &Path, store: &Store) {
    let Some(dir) = path.parent() else { return };
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    if let Ok(bytes) = serde_json::to_vec(store) {
        let _ = atomic_file::write(path, &bytes);
    }
}

/// Merge this render's stdin readings into the shared file and return what to display.
/// Writes only when the merged content differs from what was on disk (idle windows re-sending
/// the same numbers never touch the file). Never fails: an unreadable/unwritable home just
/// means "no shared store".
pub fn reconcile(
    cache_dir: &Path,
    now: f64,
    responded_at: Option<f64>,
    five: Option<Reading>,
    seven: Option<Reading>,
) -> (Option<Reading>, Option<Reading>) {
    let path = store_path(cache_dir);
    let on_disk = load(&path);
    let merged = Store {
        five_hour: merge(
            on_disk.five_hour.clone(),
            five,
            responded_at,
            now,
            FIVE_HOUR_S,
        ),
        seven_day: merge(
            on_disk.seven_day.clone(),
            seven,
            responded_at,
            now,
            SEVEN_DAY_S,
        ),
    };
    if merged != on_disk {
        save(&path, &merged);
    }
    (merged.five_hour, merged.seven_day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{FIVE_HOUR_S, SEVEN_DAY_S};

    fn r(used: f64, reset: f64, at: f64) -> Option<Reading> {
        Some(Reading {
            used_pct: used,
            resets_at: reset,
            observed_at: at,
            lowered_at: None,
        })
    }

    #[test]
    fn merge_rules() {
        let now = 1000.0;
        let len = FIVE_HOUR_S;
        // nothing stored → incoming
        assert_eq!(
            merge(None, r(5.0, 5000.0, now), None, now, len),
            r(5.0, 5000.0, now)
        );
        // same reset: higher percentage wins, whichever side it is on (usage only grows in a window)
        assert_eq!(
            merge(r(9.0, 5000.0, 900.0), r(5.0, 5000.0, now), None, now, len),
            r(9.0, 5000.0, 900.0)
        );
        assert_eq!(
            merge(r(5.0, 5000.0, 900.0), r(9.0, 5000.0, now), None, now, len),
            r(9.0, 5000.0, now)
        );
        // later reset replaces, earlier reset is ignored
        assert_eq!(
            merge(r(90.0, 5000.0, 900.0), r(1.0, 23000.0, now), None, now, len),
            r(1.0, 23000.0, now)
        );
        assert_eq!(
            merge(r(1.0, 23000.0, 900.0), r(90.0, 5000.0, now), None, now, len),
            r(1.0, 23000.0, 900.0)
        );
        // a stored reading whose window already rolled over (> 60 s past reset) is dropped
        assert_eq!(merge(r(50.0, 900.0, 800.0), None, None, now, len), None);
        assert_eq!(
            merge(r(50.0, 950.0, 800.0), None, None, now, len),
            r(50.0, 950.0, 800.0)
        ); // inside the 60 s grace
           // an implausible incoming reset (further than window + 1 day) is ignored
        assert_eq!(
            merge(None, r(5.0, now + len + 86400.0 + 1.0, now), None, now, len),
            None
        );
        assert_eq!(
            merge(None, r(5.0, now + len + 86400.0 - 1.0, now), None, now, len),
            r(5.0, now + len + 86400.0 - 1.0, now)
        );
        // no stored, no incoming
        assert_eq!(merge(None, None, None, now, SEVEN_DAY_S), None);
    }

    #[test]
    fn a_later_response_can_lower_the_percentage_and_idle_sessions_cannot_undo_it() {
        let (now, len, reset) = (1000.0, FIVE_HOUR_S, 5000.0);
        let step = |stored: &Option<Reading>, pct: f64, at: f64| {
            merge(stored.clone(), r(pct, reset, at), Some(at), now, len)
        };
        let pct = |x: &Option<Reading>| x.as_ref().unwrap().used_pct;
        let high = r(60.0, reset, 500.0);
        // an idle session's older, lower reading changes nothing
        assert_eq!(step(&high, 20.0, 400.0), high);
        // nor does a small gap, or a reading whose response time is unknown
        assert_eq!(step(&high, 58.0, 600.0), high);
        assert_eq!(
            merge(high.clone(), r(20.0, reset, now), None, now, len),
            high
        );
        // a later response well below it does
        let low = step(&high, 15.0, 600.0);
        assert_eq!(
            (pct(&low), low.as_ref().unwrap().lowered_at),
            (15.0, Some(600.0))
        );
        // the session that still sends 60 from before the drop is ignored, now and after growth
        assert_eq!(step(&low, 60.0, 500.0), low);
        let grown = step(&low, 17.0, 700.0);
        assert_eq!(pct(&grown), 17.0);
        assert_eq!(step(&grown, 60.0, 500.0), grown);
        // a real rise after the drop counts
        assert_eq!(pct(&step(&grown, 60.0, 800.0)), 60.0);
    }

    #[test]
    fn reads_a_store_written_by_0_1_0() {
        let s: Store = serde_json::from_str(
            r#"{"five_hour":{"used_pct":1.0,"resets_at":5000.0,"observed_at":900.0},"seven_day":null}"#,
        )
        .unwrap();
        assert_eq!(s.five_hour, r(1.0, 5000.0, 900.0));
    }

    #[test]
    fn reconcile_round_trips_through_the_file_and_writes_only_on_change() {
        let home = tempfile::tempdir().unwrap();
        let now = 1793060340.0;
        let five = r(1.0, 1793077200.0, now);
        let seven = r(16.0, 1793304000.0, now);
        // first render writes the store
        let (m5, m7) = reconcile(home.path(), now, None, five.clone(), seven.clone());
        assert_eq!((m5, m7), (five.clone(), seven.clone()));
        let path = store_path(home.path());
        let first = std::fs::read_to_string(&path).unwrap();
        // an idle window re-sending an older, lower reading gets the shared (higher) value back
        // and does not rewrite the file
        let (m5, m7) = reconcile(
            home.path(),
            now + 5.0,
            None,
            r(0.0, 1793077200.0, now + 5.0),
            r(5.0, 1793304000.0, now + 5.0),
        );
        assert_eq!(m5.unwrap().used_pct, 1.0);
        assert_eq!(m7.unwrap().used_pct, 16.0);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), first);
        // a session that just started (no rate_limits in stdin) is backfilled from the store
        let (m5, m7) = reconcile(home.path(), now + 6.0, None, None, None);
        assert_eq!(m5.map(|x| x.used_pct), Some(1.0));
        assert_eq!(m7.map(|x| x.used_pct), Some(16.0));
        // a fresh higher reading updates the file
        let (_, m7only) = reconcile(
            home.path(),
            now + 7.0,
            None,
            None,
            r(20.0, 1793304000.0, now + 7.0),
        );
        assert_eq!(m7only.unwrap().used_pct, 20.0);
        assert_ne!(std::fs::read_to_string(&path).unwrap(), first);
        // unreadable home: behaves as "no store", returns the incoming reading
        let (m5, _) = reconcile(
            std::path::Path::new("/nonexistent/csr-home"),
            now,
            None,
            five.clone(),
            None,
        );
        assert_eq!(m5, five);
    }
}
