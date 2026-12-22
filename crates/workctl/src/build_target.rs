//! Deterministic, checkout-isolated Cargo target directory resolution.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};

/// Cargo environment variable controlling where Cargo writes build artifacts.
pub const CARGO_TARGET_DIR_ENV: &str = "CARGO_TARGET_DIR";

/// Optional root directory under which `workctl` derives per-checkout target directories.
pub const SHARED_TARGET_ROOT_ENV: &str = "WORKCTL_CARGO_TARGET_ROOT";

/// How `workctl` derived the checkout-isolated Cargo target directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetDirOrigin {
    /// Default `<checkout>/target` when no shared root or checkout-scoped ambient target was set.
    CheckoutDefault,
    /// Reused an ambient `CARGO_TARGET_DIR` already scoped inside the checkout's own target root.
    CheckoutScopedAmbient,
    /// Overrode a cross-checkout or external ambient `CARGO_TARGET_DIR` with the checkout's target root.
    OverrodeForeignAmbient,
    /// Derived a deterministic `<shared-root>/<slug>-<hash>` subdirectory under `WORKCTL_CARGO_TARGET_ROOT`.
    SharedRootKeyed,
}

/// Controls whether checkout-scoped subdirectories of `CARGO_TARGET_DIR` are preserved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetResolutionPolicy {
    /// Always pin strictly to the checkout's canonical base target directory (`integrate verify`).
    StrictCheckoutBase,
    /// Preserve ambient `CARGO_TARGET_DIR` when it is inside the checkout's base target directory (`exec-build`).
    AllowCheckoutScopedSubdir,
}

/// Deterministic, checkout-isolated `CARGO_TARGET_DIR` resolution result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTargetDir {
    /// Canonicalized checkout root path (without Windows `\\?\` verbatim prefixes).
    pub checkout_root: PathBuf,
    /// Resolved `CARGO_TARGET_DIR` exported to spawned build or verification subprocesses.
    pub target_dir: PathBuf,
    /// Origin explaining how `target_dir` was derived.
    pub origin: TargetDirOrigin,
}

/// Resolves the checkout-isolated Cargo target directory using the current process environment.
// @spec WCTL-BUILD-001, WCTL-BUILD-002
pub fn resolve_for_checkout(
    checkout_root: &Path,
    cwd: Option<&Path>,
    policy: TargetResolutionPolicy,
) -> Result<ResolvedTargetDir> {
    let effective_cwd = match cwd {
        Some(dir) => dir.to_path_buf(),
        None => std::env::current_dir().context("failed to determine current working directory")?,
    };
    let ambient = std::env::var_os(CARGO_TARGET_DIR_ENV);
    let shared = std::env::var_os(SHARED_TARGET_ROOT_ENV);
    Ok(resolve_checkout_target_dir(
        checkout_root,
        &effective_cwd,
        ambient.as_deref(),
        shared.as_deref(),
        policy,
    ))
}

/// Resolves a deterministic, checkout-isolated Cargo target directory from explicit inputs.
// @spec WCTL-BUILD-001, WCTL-BUILD-002
#[must_use]
pub fn resolve_checkout_target_dir(
    checkout_root: &Path,
    cwd: &Path,
    ambient_target_dir: Option<&OsStr>,
    shared_target_root: Option<&OsStr>,
    policy: TargetResolutionPolicy,
) -> ResolvedTargetDir {
    let canonical_checkout = canonicalize_best_effort(checkout_root);
    let (base_target, base_origin) = derive_base_target(&canonical_checkout, shared_target_root);

    let Some(raw_ambient) = ambient_target_dir.filter(|raw| !is_blank_os_str(raw)) else {
        return ResolvedTargetDir {
            checkout_root: canonical_checkout,
            target_dir: base_target,
            origin: base_origin,
        };
    };

    let ambient_path = resolve_against_base(Path::new(raw_ambient), cwd);
    let canonical_ambient = canonicalize_best_effort(&ambient_path);
    if is_same_or_descendant(&canonical_ambient, &base_target) {
        if policy == TargetResolutionPolicy::AllowCheckoutScopedSubdir {
            let origin = if base_origin == TargetDirOrigin::SharedRootKeyed
                && paths_equal(&canonical_ambient, &base_target)
            {
                TargetDirOrigin::SharedRootKeyed
            } else {
                TargetDirOrigin::CheckoutScopedAmbient
            };
            return ResolvedTargetDir {
                checkout_root: canonical_checkout,
                target_dir: canonical_ambient,
                origin,
            };
        }
        return ResolvedTargetDir {
            checkout_root: canonical_checkout,
            target_dir: base_target,
            origin: base_origin,
        };
    }

    let origin = if base_origin == TargetDirOrigin::SharedRootKeyed {
        TargetDirOrigin::SharedRootKeyed
    } else {
        TargetDirOrigin::OverrodeForeignAmbient
    };
    ResolvedTargetDir {
        checkout_root: canonical_checkout,
        target_dir: base_target,
        origin,
    }
}

fn derive_base_target(
    canonical_checkout: &Path,
    shared_target_root: Option<&OsStr>,
) -> (PathBuf, TargetDirOrigin) {
    if let Some(raw_shared) = shared_target_root.filter(|raw| !is_blank_os_str(raw)) {
        let shared_abs = resolve_against_base(Path::new(raw_shared), canonical_checkout);
        let canonical_shared = canonicalize_best_effort(&shared_abs);
        let key = checkout_directory_key(canonical_checkout);
        return (canonical_shared.join(key), TargetDirOrigin::SharedRootKeyed);
    }
    (
        canonical_checkout.join("target"),
        TargetDirOrigin::CheckoutDefault,
    )
}

fn resolve_against_base(path: &Path, base: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn is_blank_os_str(value: &OsStr) -> bool {
    value.is_empty() || value.to_str().is_some_and(|text| text.trim().is_empty())
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    let stripped = strip_windows_verbatim(path.to_path_buf());
    let cleaned = lexical_normalize(&stripped);
    if let Ok(canon) = fs::canonicalize(&cleaned) {
        return strip_windows_verbatim(canon);
    }
    canonicalize_existing_ancestor(&cleaned).unwrap_or(cleaned)
}

fn canonicalize_existing_ancestor(cleaned: &Path) -> Option<PathBuf> {
    let mut missing = Vec::new();
    let mut cursor = cleaned;
    while let Some(name) = cursor.file_name() {
        missing.push(name.to_os_string());
        cursor = cursor.parent()?;
        if cursor.as_os_str().is_empty() {
            break;
        }
        if let Ok(canon_parent) = fs::canonicalize(cursor) {
            let mut resolved = strip_windows_verbatim(canon_parent);
            for part in missing.into_iter().rev() {
                resolved.push(part);
            }
            return Some(resolved);
        }
    }
    None
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut prefix_or_root = PathBuf::new();
    let mut normals: Vec<OsString> = Vec::new();
    let mut leading_parents = 0_usize;
    let mut has_root = false;

    for component in path.components() {
        match component {
            Component::Prefix(prefix) => prefix_or_root.push(prefix.as_os_str()),
            Component::RootDir => {
                prefix_or_root.push(component.as_os_str());
                has_root = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if normals.pop().is_none() && !has_root {
                    leading_parents += 1;
                }
            }
            Component::Normal(part) => normals.push(part.to_os_string()),
        }
    }

    let mut out = prefix_or_root;
    for _ in 0..leading_parents {
        out.push("..");
    }
    for part in normals {
        out.push(part);
    }
    out
}

#[cfg(windows)]
fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path;
    };
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path
}

#[cfg(not(windows))]
fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    path
}

fn is_same_or_descendant(candidate: &Path, base: &Path) -> bool {
    let cand_parts = normalized_components(candidate);
    let base_parts = normalized_components(base);
    cand_parts.len() >= base_parts.len()
        && cand_parts
            .iter()
            .zip(base_parts.iter())
            .all(|(cand, root)| cand == root)
}

fn paths_equal(left: &Path, right: &Path) -> bool {
    normalized_components(left) == normalized_components(right)
}

fn normalized_components(path: &Path) -> Vec<String> {
    path.components()
        .map(|component| {
            let text = component.as_os_str().to_string_lossy();
            #[cfg(windows)]
            {
                text.to_ascii_lowercase()
            }
            #[cfg(not(windows))]
            {
                text.into_owned()
            }
        })
        .collect()
}

fn checkout_directory_key(canonical_checkout: &Path) -> String {
    let leaf = canonical_checkout.file_name().map_or_else(
        || "checkout".to_owned(),
        |name| sanitize_slug(&name.to_string_lossy()),
    );
    let hash_input = normalized_components(canonical_checkout).join("/");
    let digest = fnv1a_64(&hash_input);
    format!("{leaf}-{digest:016x}")
}

fn sanitize_slug(raw: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 24 {
            break;
        }
    }
    let trimmed = slug.trim_end_matches('-');
    if trimmed.is_empty() {
        "checkout".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn fnv1a_64(input: &str) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_workspace(label: &str) -> Result<PathBuf> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let root = std::env::temp_dir().join(format!(
            "workctl-build-target-{label}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&root)?;
        Ok(root)
    }

    // @spec WCTL-BUILD-001, WCTL-BUILD-002
    #[test]
    fn distinct_checkouts_resolve_distinct_targets_even_with_cross_checkout_ambient() -> Result<()>
    {
        let root = temp_workspace("distinct")?;
        let main_tree = root.join("example-project");
        let wt_a = root.join("wt-t-067");
        let wt_b = root.join("wt-t-068");
        for dir in [&main_tree, &wt_a, &wt_b] {
            fs::create_dir_all(dir)?;
        }

        let main_target = main_tree.join("target");
        let res_a = resolve_checkout_target_dir(
            &wt_a,
            &wt_a,
            Some(main_target.as_os_str()),
            None,
            TargetResolutionPolicy::StrictCheckoutBase,
        );
        let res_b = resolve_checkout_target_dir(
            &wt_b,
            &wt_b,
            Some(res_a.target_dir.as_os_str()),
            None,
            TargetResolutionPolicy::StrictCheckoutBase,
        );

        assert_eq!(res_a.origin, TargetDirOrigin::OverrodeForeignAmbient);
        assert_eq!(res_b.origin, TargetDirOrigin::OverrodeForeignAmbient);
        assert_ne!(res_a.target_dir, res_b.target_dir);
        assert_eq!(res_a.target_dir, res_a.checkout_root.join("target"));
        assert_eq!(res_b.target_dir, res_b.checkout_root.join("target"));
        assert!(!res_a.target_dir.to_string_lossy().starts_with(r"\\?\"));
        assert!(!res_b.target_dir.to_string_lossy().starts_with(r"\\?\"));

        fs::remove_dir_all(&root)?;
        Ok(())
    }

    // @spec WCTL-BUILD-001
    #[test]
    fn repeated_runs_in_same_checkout_are_deterministic_for_cache_reuse() -> Result<()> {
        let root = temp_workspace("deterministic")?;
        let wt = root.join("wt-t-067");
        let shared = root.join("shared-cache");
        fs::create_dir_all(&wt)?;
        fs::create_dir_all(&shared)?;

        let first = resolve_checkout_target_dir(
            &wt,
            &wt,
            None,
            None,
            TargetResolutionPolicy::StrictCheckoutBase,
        );
        let second = resolve_checkout_target_dir(
            &wt,
            &wt,
            Some(OsStr::new("   ")),
            None,
            TargetResolutionPolicy::AllowCheckoutScopedSubdir,
        );
        assert_eq!(first.target_dir, second.target_dir);
        assert_eq!(first.origin, TargetDirOrigin::CheckoutDefault);
        assert_eq!(second.origin, TargetDirOrigin::CheckoutDefault);

        let shared_first = resolve_checkout_target_dir(
            &wt,
            &wt,
            None,
            Some(shared.as_os_str()),
            TargetResolutionPolicy::StrictCheckoutBase,
        );
        let shared_second = resolve_checkout_target_dir(
            &wt,
            &wt,
            Some(shared_first.target_dir.as_os_str()),
            Some(shared.as_os_str()),
            TargetResolutionPolicy::AllowCheckoutScopedSubdir,
        );
        assert_eq!(shared_first.target_dir, shared_second.target_dir);
        assert_eq!(shared_first.origin, TargetDirOrigin::SharedRootKeyed);
        assert_eq!(shared_second.origin, TargetDirOrigin::SharedRootKeyed);

        fs::remove_dir_all(&root)?;
        Ok(())
    }

    // @spec WCTL-BUILD-001, WCTL-BUILD-002
    #[test]
    fn shared_root_distinguishes_same_leaf_names_at_different_paths() -> Result<()> {
        let root = temp_workspace("shared-leaf")?;
        let left = root.join("alpha").join("repo");
        let right = root.join("beta").join("repo");
        let shared = root.join("cache");
        for dir in [&left, &right, &shared] {
            fs::create_dir_all(dir)?;
        }

        let res_left = resolve_checkout_target_dir(
            &left,
            &left,
            Some(right.join("target").as_os_str()),
            Some(shared.as_os_str()),
            TargetResolutionPolicy::StrictCheckoutBase,
        );
        let res_right = resolve_checkout_target_dir(
            &right,
            &right,
            Some(res_left.target_dir.as_os_str()),
            Some(shared.as_os_str()),
            TargetResolutionPolicy::AllowCheckoutScopedSubdir,
        );

        assert_eq!(res_left.origin, TargetDirOrigin::SharedRootKeyed);
        assert_eq!(res_right.origin, TargetDirOrigin::SharedRootKeyed);
        assert_ne!(res_left.target_dir, res_right.target_dir);
        assert!(is_same_or_descendant(
            &res_left.target_dir,
            &canonicalize_best_effort(&shared)
        ));
        assert!(is_same_or_descendant(
            &res_right.target_dir,
            &canonicalize_best_effort(&shared)
        ));

        fs::remove_dir_all(&root)?;
        Ok(())
    }

    // @spec WCTL-BUILD-002
    #[test]
    fn relative_escaping_and_non_target_ambient_paths_are_overridden() -> Result<()> {
        let root = temp_workspace("escaping")?;
        let main_tree = root.join("main");
        let wt = root.join("wt-t-067");
        fs::create_dir_all(&main_tree)?;
        fs::create_dir_all(&wt)?;

        let escaping = resolve_checkout_target_dir(
            &wt,
            &wt,
            Some(OsStr::new("../main/target")),
            None,
            TargetResolutionPolicy::AllowCheckoutScopedSubdir,
        );
        assert_eq!(escaping.origin, TargetDirOrigin::OverrodeForeignAmbient);
        assert_eq!(escaping.target_dir, escaping.checkout_root.join("target"));

        let dotdot = resolve_checkout_target_dir(
            &wt,
            &wt,
            Some(OsStr::new("target/../../main/target")),
            None,
            TargetResolutionPolicy::AllowCheckoutScopedSubdir,
        );
        assert_eq!(dotdot.origin, TargetDirOrigin::OverrodeForeignAmbient);
        assert_eq!(dotdot.target_dir, dotdot.checkout_root.join("target"));

        let sibling_prefix = resolve_checkout_target_dir(
            &wt,
            &wt,
            Some(wt.join("target-other").as_os_str()),
            None,
            TargetResolutionPolicy::AllowCheckoutScopedSubdir,
        );
        assert_eq!(
            sibling_prefix.origin,
            TargetDirOrigin::OverrodeForeignAmbient
        );
        assert_eq!(
            sibling_prefix.target_dir,
            sibling_prefix.checkout_root.join("target")
        );

        let local_sub = resolve_checkout_target_dir(
            &wt,
            &wt,
            Some(OsStr::new("target/custom")),
            None,
            TargetResolutionPolicy::AllowCheckoutScopedSubdir,
        );
        assert_eq!(local_sub.origin, TargetDirOrigin::CheckoutScopedAmbient);
        assert_eq!(
            local_sub.target_dir,
            local_sub.checkout_root.join("target").join("custom")
        );

        let strict_sub = resolve_checkout_target_dir(
            &wt,
            &wt,
            Some(OsStr::new("target/custom")),
            None,
            TargetResolutionPolicy::StrictCheckoutBase,
        );
        assert_eq!(strict_sub.origin, TargetDirOrigin::CheckoutDefault);
        assert_eq!(
            strict_sub.target_dir,
            strict_sub.checkout_root.join("target")
        );

        fs::remove_dir_all(&root)?;
        Ok(())
    }

    // @spec WCTL-BUILD-001
    #[test]
    fn windows_verbatim_and_mixed_separators_normalize_deterministically() {
        let slug = sanitize_slug("Worktree T-067 (Final)!");
        assert_eq!(slug, "worktree-t-067-final");
        assert_eq!(sanitize_slug("!!!"), "checkout");

        #[cfg(windows)]
        {
            let stripped = strip_windows_verbatim(PathBuf::from(r"\\?\C:\Users\dev\wt-t-067"));
            assert_eq!(stripped, PathBuf::from(r"C:\Users\dev\wt-t-067"));
            let unc = strip_windows_verbatim(PathBuf::from(r"\\?\UNC\server\share\wt"));
            assert_eq!(unc, PathBuf::from(r"\\server\share\wt"));
            assert_eq!(
                checkout_directory_key(Path::new(r"C:\Users\Dev\wt-t-067")),
                checkout_directory_key(Path::new("c:/users/dev/wt-t-067"))
            );
        }
    }
}
