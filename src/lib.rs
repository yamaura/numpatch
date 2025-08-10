//! Annotate numeric differences inside a [`gitpatch::Patch`] with absolute and
//! relative tolerances.
//!
//! This crate exposes a single helper [`annotate_numeric_diffs`] which takes an
//! already‑parsed unified diff (represented by the `gitpatch` crate’s
//! [`Patch`]), performs **token‑level** comparison _only_ on lines that were
//! replaced (a `Remove` immediately followed by an `Add` inside a hunk),
//! detects numeric tokens and, for every numeric change, appends a short
//! annotation in the form
//!
//! ```text
//! <new_number> (atol=<Δ>, rtol=<Δ>)
//! ```
//!
//! where:
//! * `atol` = `|new − old|`  (absolute difference)
//! * `rtol` = `|new − old| / max(|new|, |old|, eps)`
//!
//! The function returns a newly‑created [`Patch`] whose lifetime is `'static`
//! (all strings are leaked – acceptable for short‑lived CLI tools).  Downstream
//! code can then `println!("{}", patch)` or marshal it further.
//!
//! # Example
//! ```rust
//! # use numpatch::annotate_numeric_diffs;
//! # use gitpatch::Patch;
//! let raw = r#"--- a/sample.txt
//! +++ b/sample.txt
//! @@ -1 +1 @@
//! -threshold = 0.95
//! +threshold = 0.97
//! "#;
//! let original = Patch::from_single(raw).unwrap();
//! let annotated = annotate_numeric_diffs(&original);
//! assert!(annotated.to_string().contains("0.97 (atol=0.0200,"));
//! ```

use gitpatch::{Hunk, Line, Patch};
use regex::Regex;
use std::borrow::Cow;

/// Annotate all numeric token differences with `atol` / `rtol` comments.
///
/// * `patch` – input unified diff parsed by *gitpatch*.
///
/// The returned [`Patch`] owns **leaked** (``'static``) strings so that its
/// lifetime is completely decoupled from the input.  This greatly simplifies
/// the API while keeping the implementation self‑contained in a single file.
pub fn annotate_numeric_diffs<'a>(patch: &Patch<'a>) -> Patch<'static> {
    // Compile once.
    let number_re = Regex::new(r"[-+]?(?:\d*\.\d+|\d+)(?:[eE][-+]?\d+)?").unwrap();

    let mut new_hunks: Vec<Hunk<'static>> = Vec::with_capacity(patch.hunks.len());

    for h in &patch.hunks {
        let mut lines_out: Vec<Line<'static>> = Vec::with_capacity(h.lines.len());
        let mut i = 0;
        while i < h.lines.len() {
            match (&h.lines[i], h.lines.get(i + 1)) {
                (Line::Remove(old_line), Some(Line::Add(new_line))) => {
                    // Annotate numeric differences between the two lines.
                    let annotated_new = annotate_line_pair(
                        old_line,
                        new_line,
                        &number_re,
                    );
                    lines_out.push(Line::Remove(leak_str((*old_line).to_owned())));
                    lines_out.push(Line::Add(leak_str(annotated_new)));
                    i += 2; // Skip the pair.
                }
                (line, _) => {
                    // Copy the line verbatim (but leak it to 'static).
                    lines_out.push(copy_line_static(line));
                    i += 1;
                }
            }
        }

        let new_hunk = Hunk {
            old_range: h.old_range.clone(),
            new_range: h.new_range.clone(),
            range_hint: leak_str(h.range_hint.to_owned()),
            lines: lines_out,
        };
        new_hunks.push(new_hunk);
    }

    // Build the new Patch.
    Patch {
        old: copy_file_static(&patch.old),
        new: copy_file_static(&patch.new),
        hunks: new_hunks,
        end_newline: patch.end_newline,
    }
}

/// Annotate numeric token differences between a removed and added line.
fn annotate_line_pair(old: &str, new_: &str, re: &Regex) -> String {
    // Collect numeric tokens from the old line in order.
    let old_nums: Vec<f64> = re
        .find_iter(old)
        .filter_map(|m| m.as_str().parse::<f64>().ok())
        .collect();

    let mut idx = 0;
    re.replace_all(new_, |caps: &regex::Captures| {
        let new_txt = caps.get(0).unwrap().as_str();
        let new_val = new_txt.parse::<f64>().unwrap_or(0.0);
        let old_val_opt = old_nums.get(idx).copied();
        idx += 1;
        if let Some(old_val) = old_val_opt {
            let diff = (new_val - old_val).abs();
            let eps = 1e-12_f64;
            let denom = new_val.abs().max(old_val.abs()).max(eps);
            let rel = diff / denom;
            format!(
                "{} (atol={:.4}, rtol={:.4})",
                new_txt, diff, rel
            )
        } else {
            new_txt.to_string()
        }
    })
    .into_owned()
}

/// Copy a [`gitpatch::Line`] into an owned, `'static` version.
fn copy_line_static(line: &Line<'_>) -> Line<'static> {
    match line {
        Line::Add(s) => Line::Add(leak_str((*s).to_owned())),
        Line::Remove(s) => Line::Remove(leak_str((*s).to_owned())),
        Line::Context(s) => Line::Context(leak_str((*s).to_owned())),
    }
}

/// Deep‑clone a [`gitpatch::File`] into an owned, `'static` version.
fn copy_file_static(file: &gitpatch::File<'_>) -> gitpatch::File<'static> {
    gitpatch::File {
        path: Cow::Owned(file.path.to_string()),
        meta: file.meta.as_ref().map(|m| m.clone_static()),
    }
}

/// Leak a string and obtain a reference with `'static` lifetime.
fn leak_str(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

// --- Blanket implementation for FileMetadata to clone into 'static ---
trait CloneStatic {
    type Out;
    fn clone_static(&self) -> Self::Out;
}

impl<'a> CloneStatic for gitpatch::FileMetadata<'a> {
    type Out = gitpatch::FileMetadata<'static>;
    fn clone_static(&self) -> Self::Out {
        match self {
            gitpatch::FileMetadata::DateTime(dt) => gitpatch::FileMetadata::DateTime(dt.clone()),
            gitpatch::FileMetadata::Other(s) => gitpatch::FileMetadata::Other(Cow::Owned(s.to_string())),
        }
    }
}

// --------------------------------------------------------------------------------
// Tests
// --------------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use gitpatch::Patch;

    const SAMPLE: &str = "\
--- a/config.txt\n\
+++ b/config.txt\n\
@@ -1,3 +1,3 @@\n\
-volume = 0.75\n\
+volume = 0.90\n";

    #[test]
    fn annotates_numeric_diffs() {
        let patch = Patch::from_single(SAMPLE).unwrap();
        let out = annotate_numeric_diffs(&patch);
        let rendered = out.to_string();
        // Should contain an annotation after 0.90
        assert!(rendered.contains("0.90 (atol=0.1500, rtol="));
        // Should still render as valid unified diff (basic heuristic: starts with header)
        assert!(rendered.starts_with("--- a/config.txt"));
    }
}

