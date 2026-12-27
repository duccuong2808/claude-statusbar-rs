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
    /// When a later response last lowered the percentage or moved the reset earlier (another
    /// account). Readings from before then are out of date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lowered_at: Option<f64>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct Store {
    pub five_hour: Option<Reading>,
    pub seven_day: Option<Reading>,
    /// Hash of the account the readings belong to; `None` until one was seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch: Option<Switch>,
}

/// The last change of account, kept to recognize what idle sessions still send from before it.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct Switch {
    /// The old account is known to have been in use until here.
    pub before: f64,
    /// The first render that saw the new account.
    pub at: f64,
    /// When the old account's windows reset.
    pub five_hour: Option<f64>,
    pub seven_day: Option<f64>,
}

impl Switch {
    /// Whether a session's readings are from before the switch. Those from between `before` and
    /// `at`, or without a date, are when they name the same resets as the old account.
    fn predates(
        &self,
        responded_at: Option<f64>,
        five: Option<&Reading>,
        seven: Option<&Reading>,
        now: f64,
    ) -> bool {
        match responded_at {
            Some(t) if t > self.at => return false,
            Some(t) if t <= self.before => return true,
            _ => {}
        }
        let same = |r: Option<&Reading>, old: Option<f64>| {
            let r = r.filter(|r| !rolled_over(r.resets_at, now))?;
            Some(r.resets_at == old?)
        };
        match (same(five, self.five_hour), same(seven, self.seven_day)) {
            (None, None) => false,
            (a, b) => a != Some(false) && b != Some(false),
        }
    }
}

/// The shared file. A `$CLAUDE_CONFIG_DIR` (its hash) has a login of its own, so a file of its
/// own too: two directories signed in to different accounts would undo each other's readings.
pub fn store_path(cache_dir: &Path, config_dir: Option<u64>) -> PathBuf {
    cache_dir.join(match config_dir {
        None => "rate_latest.json".to_string(),
        Some(h) => format!("rate_latest-{h:016x}.json"),
    })
}

/// Takes note of the account now signed in. When it is not the one the readings belong to, they
/// are dropped. An unknown account changes nothing.
fn sign_in(mut store: Store, account: Option<u64>, now: f64) -> Store {
    // A switch in the future (the clock was stepped back) would hide every reading.
    store.switch = store.switch.filter(|s| s.at <= now);
    let Some(account) = account else { return store };
    match store.account {
        Some(a) if a != account => {
            let observed = [&store.five_hour, &store.seven_day]
                .into_iter()
                .flatten()
                .map(|r| r.observed_at);
            let before = observed
                .chain(store.switch.map(|s| s.at))
                .filter(|t| *t <= now)
                .fold(0.0, f64::max);
            Store {
                account: Some(account),
                switch: Some(Switch {
                    before,
                    at: now,
                    five_hour: store.five_hour.map(|r| r.resets_at),
                    seven_day: store.seven_day.map(|r| r.resets_at),
                }),
                ..Store::default()
            }
        }
        _ => Store {
            account: Some(account),
            ..store
        },
    }
}

/// Whether a window that resets at `resets_at` is over, the grace period included.
#[must_use]
pub fn rolled_over(resets_at: f64, now: f64) -> bool {
    resets_at <= now - ROLLOVER_GRACE_S
}

/// Whether `resets_at` lies further ahead than a window of `window_len` can reach (with a day to
/// spare).
#[must_use]
pub fn too_far(resets_at: f64, now: f64, window_len: f64) -> bool {
    resets_at > now + window_len + 86400.0
}

fn plausible(r: &Reading, now: f64, window_len: f64) -> bool {
    !rolled_over(r.resets_at, now) && !too_far(r.resets_at, now, window_len)
}

/// Merge rule for one window: drop anything rolled over or implausible; a later `resets_at`
/// replaces; an earlier one is ignored, unless it comes from a later API response and has not
/// passed yet: one account's resets only move forward, so that is another account. Within one
/// window usage normally only grows, so the higher percentage wins, except that a clearly lower
/// reading from a later API response replaces the stored one. Idle sessions still sending what
/// they saw before such a replacement cannot undo it, not even once the stored window is over:
/// a rolled-over reading that carries `lowered_at` is therefore returned, for the store only,
/// until a reading that is not out of date takes its place.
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
    // A marker from the future (the clock was stepped back) would block every reading.
    let lowered_at = stored
        .as_ref()
        .and_then(|s| s.lowered_at)
        .filter(|l| *l <= now);
    let outdated = matches!((responded_at, lowered_at), (Some(t), Some(l)) if t < l);
    let stored = stored
        .filter(|s| {
            plausible(s, now, window_len) || (lowered_at.is_some() && rolled_over(s.resets_at, now))
        })
        .map(|s| Reading { lowered_at, ..s });
    let incoming = incoming.filter(|r| !outdated && plausible(r, now, window_len));
    match (stored, incoming) {
        (None, i) => i,
        (s, None) => s,
        (Some(s), Some(i)) => {
            let newer = responded_at.is_some_and(|t| t > s.observed_at);
            let same_window = i.resets_at == s.resets_at;
            let other_account = i.resets_at < s.resets_at && i.resets_at > now;
            let dropped = same_window && i.used_pct + MIN_DROP_PCT <= s.used_pct;
            let grown = same_window && i.used_pct > s.used_pct;
            if newer && (other_account || dropped) {
                Some(Reading {
                    lowered_at: responded_at,
                    ..i
                })
            } else if i.resets_at > s.resets_at || grown {
                Some(Reading { lowered_at, ..i })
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

/// Merge this render's stdin readings into the shared file at `path` and return what to display:
/// `None` for a window nothing current is known about. `account` is the one signed in now.
/// Writes only when the merged content differs from what was on disk (idle windows re-sending
/// the same numbers never touch the file). Never fails: an unreadable/unwritable home just
/// means "no shared store".
pub fn reconcile(
    path: &Path,
    account: Option<u64>,
    now: f64,
    responded_at: Option<f64>,
    five: Option<Reading>,
    seven: Option<Reading>,
) -> (Option<Reading>, Option<Reading>) {
    let on_disk = load(path);
    let store = sign_in(on_disk.clone(), account, now);
    let (five, seven) = match &store.switch {
        Some(s) if s.predates(responded_at, five.as_ref(), seven.as_ref(), now) => (None, None),
        _ => (five, seven),
    };
    let merged = Store {
        five_hour: merge(store.five_hour, five, responded_at, now, FIVE_HOUR_S),
        seven_day: merge(store.seven_day, seven, responded_at, now, SEVEN_DAY_S),
        ..store
    };
    if merged != on_disk {
        save(path, &merged);
    }
    let live = |r: &Reading| !rolled_over(r.resets_at, now);
    (merged.five_hour.filter(live), merged.seven_day.filter(live))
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
    fn a_later_response_from_another_account_replaces_a_later_reset() {
        let (now, len) = (1000.0, SEVEN_DAY_S);
        let old = r(80.0, 9000.0, 500.0);
        let step = |stored: &Option<Reading>, pct: f64, reset: f64, at: f64| {
            merge(stored.clone(), r(pct, reset, at), Some(at), now, len)
        };
        let shown = |x: &Option<Reading>| x.as_ref().map(|r| (r.used_pct, r.resets_at));
        // an older or undated response, or one for a window that is over, changes nothing
        assert_eq!(step(&old, 10.0, 5000.0, 400.0), old);
        assert_eq!(
            merge(old.clone(), r(10.0, 5000.0, now), None, now, len),
            old
        );
        assert_eq!(step(&old, 10.0, 990.0, 600.0), old);
        // a later response does replace it
        let new = step(&old, 10.0, 5000.0, 600.0);
        assert_eq!(shown(&new), Some((10.0, 5000.0)));
        // idle sessions of the old account cannot bring it back, also after the next window
        assert_eq!(step(&new, 80.0, 9000.0, 500.0), new);
        let next = step(&new, 1.0, 8000.0, 700.0);
        assert_eq!(shown(&next), Some((1.0, 8000.0)));
        assert_eq!(step(&next, 80.0, 9000.0, 500.0), next);
        // a new response from the old account can
        assert_eq!(
            shown(&step(&next, 81.0, 9000.0, 800.0)),
            Some((81.0, 9000.0))
        );
    }

    #[test]
    fn a_marker_from_the_future_blocks_nothing() {
        // the clock was stepped back after the marker was stored
        let stored = Some(Reading {
            used_pct: 5.0,
            resets_at: 900.0,
            observed_at: 800.0,
            lowered_at: Some(5000.0),
        });
        let got = merge(
            stored,
            r(9.0, 4000.0, 950.0),
            Some(950.0),
            1000.0,
            FIVE_HOUR_S,
        );
        assert_eq!(got, r(9.0, 4000.0, 950.0));
    }

    #[test]
    fn a_response_from_just_before_the_switch_was_noticed_is_told_apart_by_its_resets() {
        let home = tempfile::tempdir().unwrap();
        let path = store_path(home.path(), None);
        let run = |account, now: f64, at: f64, five, seven| {
            let (f, s) = reconcile(
                &path,
                Some(account),
                now,
                Some(at),
                r(5.0, five, at),
                r(6.0, seven, at),
            );
            (f.is_some(), s.is_some())
        };
        assert_eq!(run(1, 1000.0, 1000.0, 9000.0, 90000.0), (true, true));
        // the same numbers again at 1050 are not written, so the store does not know about them
        assert_eq!(run(1, 1050.0, 1050.0, 9000.0, 90000.0), (true, true));
        assert_eq!(run(2, 1100.0, 1050.0, 9000.0, 90000.0), (false, false));
        let before = std::fs::read_to_string(&path).unwrap();
        assert_eq!(run(2, 1160.0, 1050.0, 9000.0, 90000.0), (false, false));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        // the new account answered at 1090, before any render had seen it; one reset coincides
        assert_eq!(run(2, 1170.0, 1090.0, 9000.0, 80000.0), (true, true));
        // back again: neither account's old numbers show until a new response
        assert_eq!(run(1, 1200.0, 1090.0, 9000.0, 80000.0), (false, false));
        assert_eq!(run(1, 1210.0, 1050.0, 9000.0, 90000.0), (false, false));
        assert_eq!(run(1, 1220.0, 1220.0, 9000.0, 90000.0), (true, true));
    }

    #[test]
    fn config_directories_have_files_of_their_own() {
        let dir = Path::new("/c");
        let paths = [None, Some(1), Some(2)].map(|h| store_path(dir, h));
        assert_eq!(paths[0], Path::new("/c/rate_latest.json"));
        assert!(paths[1] != paths[0] && paths[1] != paths[2]);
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
        let reconcile = |dir: &Path, now, at, five, seven| {
            super::reconcile(&store_path(dir, None), None, now, at, five, seven)
        };
        let now = 1793060340.0;
        let five = r(1.0, 1793077200.0, now);
        let seven = r(16.0, 1793304000.0, now);
        // first render writes the store
        let (m5, m7) = reconcile(home.path(), now, None, five.clone(), seven.clone());
        assert_eq!((m5, m7), (five.clone(), seven.clone()));
        let path = store_path(home.path(), None);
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
