//! The command line's log: one line per message on stderr, which a service sends to its journal. `CIMX_LOG` sets the
//! level (`error`, `warn`, `info`, `debug` or `trace`, default `info`). Other crates get through with warnings and
//! errors only, so the journal is about cimx and the mount, not about HTTP.

/// The level `CIMX_LOG` asks for, `info` when it is unset or not a level.
pub fn level() -> log::LevelFilter {
    std::env::var("CIMX_LOG").ok().and_then(|value| value.parse().ok()).unwrap_or(log::LevelFilter::Info)
}

/// Install the log, once per process; a second call changes nothing.
pub fn init() {
    if log::set_logger(&StderrLog).is_ok() {
        log::set_max_level(level());
    }
}

struct StderrLog;

impl log::Log for StderrLog {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        let ours = ["cimx", "immich"].iter().any(|prefix| metadata.target().starts_with(prefix));
        metadata.level() <= log::max_level() && (ours || metadata.level() <= log::Level::Warn)
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let line = format!("{} {}", record.level().as_str().to_lowercase(), record.args());
            #[cfg(test)]
            captured::push(line.clone());
            eprintln!("{line}");
        }
    }

    fn flush(&self) {}
}

/// The lines logged in a test run, so a test can see what reached the log.
#[cfg(test)]
pub(crate) mod captured {
    static LINES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    pub(crate) fn push(line: String) {
        LINES.lock().expect("captured lines lock").push(line);
    }

    pub(crate) fn lines() -> Vec<String> {
        LINES.lock().expect("captured lines lock").clone()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cimx_lines_pass_from_info_and_other_crates_only_from_warnings() {
        super::init();
        log::set_max_level(log::LevelFilter::Info);
        log::info!(target: "cimx::keep", "logging test: ours at info");
        log::info!(target: "reqwest::connect", "logging test: theirs at info");
        log::warn!(target: "reqwest::connect", "logging test: theirs at warn");
        log::debug!(target: "cimx::keep", "logging test: ours at debug");
        let lines: Vec<String> = super::captured::lines().into_iter().filter(|line| line.contains("logging test")).collect();
        assert_eq!(lines, ["info logging test: ours at info", "warn logging test: theirs at warn"]);
    }
}
