//! Laravel Rust console command for clearing cached dynamic image derivatives.

use laravel::console::{Console, command};

use crate::transform::{Transform, normalize_path};
use crate::{Error, ImageConfig};

/// Deletes cached dynamic image derivatives (`laravel image:clear [path]`).
///
/// # Errors
///
/// Fails when `path` is invalid or the cache disk fails to delete the directory.
#[command("image:clear")]
pub async fn clear(
    /// Optional source image path or folder prefix (e.g. `photos/hero.jpg` or `photos`).
    path: Option<String>,
    console: &mut Console,
) -> laravel::Result<()> {
    let config = laravel::config().section::<ImageConfig>().clone();
    let root = config.cache_path.trim_matches('/');
    let directory = match &path {
        Some(p) => {
            let norm = normalize_path(p).map_err(|_| {
                Error::InvalidParameter(format!(
                    "`{p}` is not a valid image source path (example: `photos/hero.jpg`)"
                ))
            })?;
            format!("{root}/{norm}")
        }
        None => root.to_owned(),
    };

    crate::route::resolve_disk(config.cache_disk.as_deref())?
        .delete_directory(&directory)
        .await?;
    // Drop warm in-memory derivatives too, so a cleared cache is really regenerated.
    crate::memcache::clear();

    match path {
        Some(p) => console.success(format!("Cleared cached images for `{p}`.")),
        None => console.success("Cleared all cached images."),
    }

    Ok(())
}

/// Pre-generates and caches a transformed derivative (`laravel image:warm <path> [query]`).
///
/// The query may use any supported transform parameter or a named `p=<preset>`.
///
/// # Errors
///
/// Fails when the path/query is invalid or the derivative pipeline returns an error.
#[command("image:warm")]
pub async fn warm(
    /// Source image path (for example `photos/hero.jpg`).
    path: String,
    /// Optional transform query (for example `p=thumb` or `w=800&fit=cover`).
    query: Option<String>,
    console: &mut Console,
) -> laravel::Result<()> {
    let config = laravel::config().section::<ImageConfig>().clone();
    let norm = normalize_path(&path)?;
    let presets = config.preset_map()?;
    let (transform, _) = Transform::parse_with_presets(
        query.as_deref().unwrap_or(""),
        &presets,
        config.presets_only,
    )?;
    transform.validate(&config)?;
    let key = config
        .sign_key
        .clone()
        .filter(|value| !value.is_empty())
        .or_else(|| laravel::config().app.key.clone())
        .ok_or(Error::InvalidConfig(
            "set IMAGE_SIGN_KEY or APP_KEY to sign image URLs",
        ))?;
    let signed = crate::route::signed_url(&config.route, &key, norm, &transform)?;
    let http_request = laravel::axum::http::Request::builder()
        .uri(&signed)
        .body(laravel::axum::body::Body::empty())
        .map_err(|error| Error::InvalidParameter(format!("invalid warm request URI: {error}")))?;
    let request = laravel::http::Request::from_http(http_request);
    let response = crate::route::show(laravel::routing::Params(norm.to_owned()), request).await?;
    if !response.status().is_success() {
        return Err(Error::Encode(format!(
            "image:warm failed with status {}",
            response.status()
        ))
        .into());
    }
    console.success(format!("Warmed image derivative for `{path}`."));
    Ok(())
}
