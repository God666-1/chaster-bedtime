use std::sync::atomic::{AtomicBool, Ordering};

static DEBUG: AtomicBool = AtomicBool::new(false);

pub(crate) fn debug_enabled() -> bool {
    DEBUG.load(Ordering::Relaxed)
}

pub(crate) fn set_debug(enabled: bool) {
    DEBUG.store(enabled, Ordering::Relaxed);
    eprintln!(
        "logging: level set to {}",
        if enabled { "debug" } else { "normal" }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggles_runtime_log_level() {
        let initial = debug_enabled();
        set_debug(true);
        assert!(debug_enabled());
        set_debug(false);
        assert!(!debug_enabled());
        set_debug(initial);
    }
}
