//! `src/credit.ts`: the author object logged at startup (P-235, P-042).

use serde_json::{Value, json};

pub fn author() -> Value {
    json!({
        "author": "Joe Wingard",
        "linkedin": "https://www.linkedin.com/in/joewingard/",
        "github": "https://github.com/sudowing",
        "docker": "https://hub.docker.com/_/sudowing",
        "keybase": "https://keybase.io/sudowing",
        "hat_tip": { "venmo": "https://venmo.com/sudowing" }
    })
}

pub const STARTUP_MESSAGE: &str = "🤝 Let's do some work together!";

/// `logger.info(author, "🤝 Let's do some work together!")` (P-042).
pub fn log_startup(logger: &crate::log::Logger) {
    let fields = match author() {
        Value::Object(map) => map.into_iter().collect(),
        _ => crate::log::Fields::new(),
    };
    logger.info(fields, STARTUP_MESSAGE);
}

#[cfg(test)]
mod tests {
    #[test]
    fn author_keys_keep_node_order() {
        let keys: Vec<_> = super::author()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(
            keys,
            [
                "author", "linkedin", "github", "docker", "keybase", "hat_tip"
            ]
        );
    }
}
