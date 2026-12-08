//! Laravel Rust console command for clearing cached dynamic image derivatives.

use laravel::console::{Console, command};

use crate::transform::normalize_path;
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
