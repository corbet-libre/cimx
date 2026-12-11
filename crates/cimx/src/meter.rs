//! The daily meter: no run, and no two runs together, spend more of the provider's units in a UTC day than the
//! declared ceiling.
//!
//! One ledger file per UTC day in the state folder (`neurons-<date>.log`), one line per event: `reserve <id> <units>`
//! before a call, `settle <id> <units>` with what the provider reported after it. An exclusive file lock is held while
//! the day is summed and a reservation written, so two processes cannot pass the ceiling together. The last line of an
//! id counts; a reservation never settled (a process that died) keeps counting, which errs on the safe side.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

use chrono::{NaiveDate, Utc};

pub struct Meter {
    directory: PathBuf,
    ceiling: f64,
}

/// A reservation: its id and the day it was made on (a call that crosses midnight settles on that day).
#[derive(Debug, Clone, PartialEq)]
pub struct Reservation {
    pub id: String,
    pub day: NaiveDate,
    pub units: f64,
}

fn sum(text: &str) -> f64 {
    let mut last: HashMap<&str, f64> = HashMap::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        if let (Some("reserve" | "settle"), Some(id), Some(units)) = (parts.next(), parts.next(), parts.next()) {
            last.insert(id, units.parse().unwrap_or(0.0));
        }
    }
    last.values().sum()
}

impl Meter {
    pub fn new(directory: &Path, ceiling: f64) -> Meter {
        Meter { directory: directory.to_path_buf(), ceiling }
    }

    fn ledger(&self, day: NaiveDate) -> PathBuf {
        self.directory.join(format!("neurons-{day}.log"))
    }

    /// The units spent and reserved today.
    pub fn used_today(&self) -> f64 {
        std::fs::read_to_string(self.ledger(Utc::now().date_naive())).map(|text| sum(&text)).unwrap_or(0.0)
    }

    pub fn ceiling(&self) -> f64 {
        self.ceiling
    }

    /// Reserve `units` for a call; `None` when today's sum plus them would pass the ceiling.
    pub fn reserve(&self, id: &str, units: f64) -> std::io::Result<Option<Reservation>> {
        self.reserve_on(Utc::now().date_naive(), id, units)
    }

    fn reserve_on(&self, day: NaiveDate, id: &str, units: f64) -> std::io::Result<Option<Reservation>> {
        std::fs::create_dir_all(&self.directory)?;
        let mut file = OpenOptions::new().create(true).read(true).append(true).open(self.ledger(day))?;
        file.lock()?;
        let mut text = String::new();
        file.rewind()?;
        file.read_to_string(&mut text)?;
        if sum(&text) + units > self.ceiling {
            return Ok(None);
        }
        writeln!(file, "reserve {id} {units:.3}")?;
        file.sync_data()?;
        Ok(Some(Reservation { id: id.to_owned(), day, units }))
    }

    /// Replace a reservation by what the call cost.
    pub fn settle(&self, reservation: &Reservation, units: f64) -> std::io::Result<()> {
        let mut file = OpenOptions::new().create(true).append(true).open(self.ledger(reservation.day))?;
        file.lock()?;
        writeln!(file, "settle {} {units:.3}", reservation.id)?;
        file.sync_data()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservations_stop_at_the_ceiling_and_settling_frees_the_rest() {
        let directory = std::env::temp_dir().join(format!("cimx-meter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let meter = Meter::new(&directory, 30.0);
        let day = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let first = meter.reserve_on(day, "a", 12.0).unwrap().unwrap();
        let second = meter.reserve_on(day, "b", 12.0).unwrap().unwrap();
        assert!(meter.reserve_on(day, "c", 12.0).unwrap().is_none(), "24 + 12 would pass 30");
        meter.settle(&first, 8.0).unwrap();
        meter.settle(&second, 7.5).unwrap();
        assert!(meter.reserve_on(day, "c", 12.0).unwrap().is_some(), "15.5 + 12 fits");
        let text = std::fs::read_to_string(meter.ledger(day)).unwrap();
        assert!((sum(&text) - 27.5).abs() < 1e-9);
        assert!(meter.reserve_on(NaiveDate::from_ymd_opt(2026, 1, 2).unwrap(), "d", 30.0).unwrap().is_some(), "a new day starts at 0");
    }
}
