//! Take file names for per-test takes (ADR 0002 items 1–4).
//!
//! A test ID such as `tests/test_refund.py::TestRefund::test_partial[full]` becomes the
//! path `tests/test_refund.py/TestRefund/test_partial/case-full.take`, relative to the
//! takes directory:
//!
//! - The ID is split on `::`. The first part is the test file's path; its `/`-separated
//!   components become directories, the file name included. The middle parts (classes)
//!   become directories too.
//! - The last part is the test name. A parametrized test (`name[params]`) gets a
//!   directory named after the test and a file `case-<params>.take`; any other test is the
//!   file `<name>.take`.
//! - Each component is made safe: characters outside `A-Z a-z 0-9 _ . -` become `-`,
//!   leading and trailing `-` and `.` are trimmed and the result is cut to
//!   [`MAX_COMPONENT`] characters. When that changed anything, or the result is a name
//!   Windows reserves (`CON`, `NUL`, ...), `-` plus a short hash is appended. The hash of
//!   the file name is taken over the full test ID (ADR 0002 item 2); the hash of a
//!   directory over that component, so every test of one class shares a directory.
//! - The names `_main` and `_session` are Retake's: a top-level component starting with
//!   `_` is hashed as unsafe.
//!
//! Names are a pure function of the test ID, so a subset run produces the same names as
//! a full run. Two IDs that differ only in letter case would share a file on
//! case-insensitive file systems; the proxy detects that within a run and refuses the
//! second test (see the control module), rather than naming files differently depending on
//! which tests ran.
//!
//! An explicit name (ADR 0002 item 4) is a `/`-separated relative path without the
//! `.take` extension. It is used as given, and refused if any component is not already
//! safe.

use std::path::PathBuf;

/// Longest slug kept from one component, before any hash suffix. Keeps paths well under
/// the Windows 260-character limit for typical takes directories.
pub const MAX_COMPONENT: usize = 48;

/// The relative path of the take for `test_id`.
pub fn derived(test_id: &str) -> PathBuf {
    let parts: Vec<&str> = test_id.split("::").collect();
    let (dirs, last) = parts.split_at(parts.len() - 1);
    let last = last[0];
    let mut components: Vec<String> = Vec::new();
    if let Some((file, classes)) = dirs.split_first() {
        for part in file.split('/').filter(|p| !p.is_empty()) {
            components.push(dir_component(part, components.is_empty()));
        }
        for class in classes {
            components.push(dir_component(class, components.is_empty()));
        }
    }
    let leaf = match split_params(last) {
        Some((name, params)) => {
            components.push(dir_component(name, components.is_empty()));
            file_component(&format!("case-{params}"), test_id, false)
        }
        None => file_component(last, test_id, components.is_empty()),
    };
    components.push(format!("{leaf}.take"));
    components.iter().collect()
}

/// The relative path for an explicit take name, or why it is refused.
pub fn explicit(name: &str) -> Result<PathBuf, String> {
    let components: Vec<&str> = name.split('/').collect();
    let mut path = PathBuf::new();
    for (i, component) in components.iter().enumerate() {
        let (slug, changed) = slugify(component);
        if component.is_empty() || changed || reserved(&slug) || (i == 0 && slug.starts_with('_')) {
            return Err(format!(
                "take name {name:?} is not usable: each `/`-separated part must be non-empty, \
                 use only letters, digits, `_`, `.` and `-`, not start or end with `.` or \
                 `-`, be at most {MAX_COMPONENT} characters and not be a name Windows \
                 reserves; the first part must not start with `_`"
            ));
        }
        path.push(if i + 1 == components.len() {
            format!("{slug}.take")
        } else {
            slug
        });
    }
    Ok(path)
}

/// `name[params]` → `(name, params)`.
fn split_params(last: &str) -> Option<(&str, &str)> {
    let inner = last.strip_suffix(']')?;
    let open = inner.find('[')?;
    Some((&inner[..open], &inner[open + 1..]))
}

fn dir_component(raw: &str, top: bool) -> String {
    file_component(raw, raw, top)
}

/// `raw` made safe; the hash, when needed, is taken over `hash_of`.
fn file_component(raw: &str, hash_of: &str, top: bool) -> String {
    let (slug, changed) = slugify(raw);
    if !changed && !slug.is_empty() && !reserved(&slug) && !(top && slug.starts_with('_')) {
        return slug;
    }
    let hash = short_hash(hash_of);
    if slug.is_empty() {
        hash
    } else {
        format!("{slug}-{hash}")
    }
}

/// The safe form of `raw`, and whether it differs from `raw`.
fn slugify(raw: &str) -> (String, bool) {
    let mut slug = String::with_capacity(raw.len());
    for c in raw.chars() {
        let safe = c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
        if safe {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let trimmed: String = slug
        .trim_matches(|c| c == '-' || c == '.')
        .chars()
        .take(MAX_COMPONENT)
        .collect();
    let trimmed = trimmed.trim_end_matches(['-', '.']).to_owned();
    let changed = trimmed != raw;
    (trimmed, changed)
}

/// Names Windows refuses as file names, with or without an extension.
fn reserved(slug: &str) -> bool {
    let stem = slug.split('.').next().unwrap_or("").to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit())
}

/// 8 hex digits of the 64-bit FNV-1a hash of `s`'s UTF-8 bytes. Stable across platforms
/// and releases: changing it renames every hashed take.
pub fn short_hash(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:08x}", (h ^ (h >> 32)) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(id: &str) -> String {
        derived(id).to_string_lossy().replace('\\', "/")
    }

    #[test]
    fn plain_and_parametrized_tests() {
        assert_eq!(
            d("tests/test_refund.py::test_lookup"),
            "tests/test_refund.py/test_lookup.take"
        );
        assert_eq!(
            d("test_refund.py::test_partial[full]"),
            "test_refund.py/test_partial/case-full.take"
        );
        assert_eq!(
            d("test_refund.py::TestRefund::test_partial[0.5-half]"),
            "test_refund.py/TestRefund/test_partial/case-0.5-half.take"
        );
    }

    #[test]
    fn unsafe_ids_get_a_hash_of_the_full_id() {
        let id = "test_refund.py::test_partial[a b]";
        let path = d(id);
        assert_eq!(
            path,
            format!(
                "test_refund.py/test_partial/case-a-b-{}.take",
                short_hash(id)
            )
        );
        // A different ID with the same slug gets a different name.
        assert_ne!(path, d("test_refund.py::test_partial[a/b]"));
        // Unicode, empty and dot-only components.
        assert!(d("t.py::test[é]").starts_with("t.py/test/case-"));
        assert_eq!(
            d("t.py::test[]"),
            format!("t.py/test/case-{}.take", short_hash("t.py::test[]"))
        );
        assert!(!d("../x.py::test").contains(".."));
    }

    #[test]
    fn long_and_reserved_names_are_hashed() {
        let long = "x".repeat(100);
        let id = format!("t.py::test[{long}]");
        let leaf = derived(&id);
        let name = leaf.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.len() <= MAX_COMPONENT + 1 + 8 + 5, "{name}");
        assert!(name.ends_with(&format!("-{}.take", short_hash(&id))));
        assert_eq!(
            d("t.py::con"),
            format!("t.py/con-{}.take", short_hash("t.py::con"))
        );
        assert_eq!(
            d("t.py::test[NUL]"),
            "t.py/test/case-NUL.take",
            "only the whole name is reserved"
        );
    }

    #[test]
    fn reserved_retake_names_cannot_be_derived() {
        assert_ne!(d("_main"), "_main.take");
        assert_ne!(d("_session"), "_session.take");
        assert_eq!(
            d("_x.py::_helper"),
            format!("_x.py-{}/_helper.take", short_hash("_x.py"))
        );
    }

    #[test]
    fn ids_without_separator_are_one_file() {
        assert_eq!(
            d("refund works"),
            format!("refund-works-{}.take", short_hash("refund works"))
        );
        assert_eq!(d("refund"), "refund.take");
    }

    #[test]
    fn explicit_names() {
        assert_eq!(
            explicit("refund/basic").unwrap(),
            ["refund", "basic.take"].iter().collect::<PathBuf>()
        );
        for bad in [
            "", "a//b", "../x", "/abs", "a b", "_main", "x/", "con", ".hidden",
        ] {
            assert!(explicit(bad).is_err(), "{bad:?}");
        }
        assert!(explicit("dir/_inner").is_ok());
    }

    #[test]
    fn hash_is_stable() {
        assert_eq!(short_hash("abc"), "e25ef552");
        assert_ne!(short_hash("abc"), short_hash("abd"));
        assert_eq!(short_hash("abc").len(), 8);
    }
}
