//! Optional addon/plugin registry for post-transform image operations.
//!
//! Addons are opt-in named plugins selected by the signed URL parameters `addon=<name>` and
//! optional `addon_opt=<value>`. They run after the standard transform, overlay and metadata
//! stages and before encoding. This lets heavier or commercial capabilities (for example
//! background removal via a sidecar/model or branded overlays) live outside the core crate while
//! still sharing the signed-URL contract, derivative cache, encoders and metrics.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, OnceLock, RwLock};

use crate::Error;
use crate::image::Image;

/// A named post-transform plugin.
pub trait ImageAddon: fmt::Debug + Send + Sync {
    /// Addon identifier used in the `addon=` query parameter (`[A-Za-z0-9_.-]+`).
    fn name(&self) -> &str;

    /// Applies the addon to the transformed image. `options` is the decoded `addon_opt` value,
    /// or an empty string when omitted.
    ///
    /// # Errors
    ///
    /// Return [`Error::InvalidParameter`] for bad options or another [`Error`] when the addon
    /// cannot complete; the route maps it to an HTTP error response.
    fn apply(&self, image: Image, options: &str) -> Result<Image, Error>;
}

type Registry = RwLock<HashMap<String, Arc<dyn ImageAddon>>>;

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Registers (or replaces) an addon by name.
///
/// # Errors
///
/// Returns [`Error::InvalidParameter`] when the addon name is empty or contains characters other
/// than `[A-Za-z0-9_.-]`.
pub fn register_addon(addon: Arc<dyn ImageAddon>) -> Result<(), Error> {
    let name = addon.name().trim();
    if !valid_name(name) {
        return Err(Error::InvalidParameter(format!(
            "addon name `{name}` must match [A-Za-z0-9_.-] and be at most 64 characters"
        )));
    }
    if let Ok(mut guard) = registry().write() {
        guard.insert(name.to_owned(), addon);
    }
    Ok(())
}

/// Removes a registered addon. Returns `true` when one was present.
#[must_use]
pub fn unregister_addon(name: &str) -> bool {
    registry()
        .write()
        .is_ok_and(|mut guard| guard.remove(name).is_some())
}

/// Lists currently registered addon names in sorted order.
#[must_use]
pub fn registered_addons() -> Vec<String> {
    let mut names = registry()
        .read()
        .map(|guard| guard.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    names.sort();
    names
}

pub(crate) fn get_addon(name: &str) -> Option<Arc<dyn ImageAddon>> {
    registry().read().ok()?.get(name).cloned()
}

pub(crate) fn has_addon(name: &str) -> bool {
    registry()
        .read()
        .is_ok_and(|guard| guard.contains_key(name))
}

pub(crate) fn valid_addon_name(name: &str) -> bool {
    valid_name(name)
}

impl Image {
    /// Applies a registered addon by name to this image (`addon=<name>` in the fluent API).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidParameter`] when the addon is unknown or the addon itself fails.
    pub fn apply_addon(self, name: &str, options: &str) -> Result<Self, Error> {
        let addon = get_addon(name)
            .ok_or_else(|| Error::InvalidParameter(format!("unknown addon `{name}`")))?;
        addon.apply(self, options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Color;
    use crate::image::Image;

    #[derive(Debug)]
    struct WhitePaint;

    impl ImageAddon for WhitePaint {
        #[allow(clippy::unnecessary_literal_bound)]
        fn name(&self) -> &str {
            "test-paint"
        }

        fn apply(&self, _image: Image, options: &str) -> Result<Image, Error> {
            if options == "bad" {
                return Err(Error::InvalidParameter("bad options".to_owned()));
            }
            Ok(Image::create_with_color(2, 2, Color::WHITE))
        }
    }

    #[test]
    fn registry_round_trip_and_apply() {
        register_addon(Arc::new(WhitePaint)).unwrap();
        assert!(registered_addons().iter().any(|n| n == "test-paint"));
        let img = Image::create_with_color(1, 1, Color::BLACK)
            .apply_addon("test-paint", "")
            .unwrap();
        assert_eq!(img.dimensions(), (2, 2));
        assert_eq!(img.rgba().get_pixel(0, 0).0, [255, 255, 255, 255]);
        assert!(
            Image::create_with_color(1, 1, Color::BLACK)
                .apply_addon("test-paint", "bad")
                .is_err()
        );
        assert!(
            Image::create_with_color(1, 1, Color::BLACK)
                .apply_addon("missing-addon", "")
                .is_err()
        );
        assert!(unregister_addon("test-paint"));
    }
}
