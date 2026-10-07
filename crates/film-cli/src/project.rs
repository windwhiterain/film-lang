//! Loading and saving the film document, and resolving asset paths.
//!
//! A `.film` file stores asset paths **relative to the document**, so a project
//! directory can be moved or checked out anywhere. That only works if both the
//! writer and the renderer agree on the anchor, which is the job of this
//! module and nowhere else.

use crate::out::CliError;
use film_ir::Film;
use std::path::{Path, PathBuf};

/// The directory asset paths are relative to.
pub fn root_of(project: &Path) -> PathBuf {
    project
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Read a document the user wrote, tolerating a leading UTF-8 BOM.
///
/// One reader for every file the CLI opens, because one reader tolerating a
/// mark while another does not is worse than neither: it teaches the user that
/// it works everywhere. It is also the only reader that may, since the leniency
/// and the parsing have to agree about what a document is.
///
/// **Exactly one mark, and only as the very first character.** `serde_json`
/// rejects one as `expected value at line 1 column 1`, which names neither the
/// cause nor the fix, and a mark is what PowerShell's `Set-Content -Encoding
/// UTF8`, `.NET`'s `File.WriteAllText` and several editors write without being
/// asked — so refusing it fails a perfectly good document with a message
/// pointing nowhere. Trimming anything else, whitespace included, would let a
/// genuinely malformed document start passing for a reason that nobody reading
/// this could reconstruct.
pub fn read_document(path: &Path) -> std::io::Result<String> {
    let text = std::fs::read_to_string(path)?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

pub fn load(project: &Path) -> Result<Film, CliError> {
    let text = read_document(project).map_err(|e| {
        CliError::Usage(format!(
            "cannot read `{}`: {e}\nCreate it first with `film-lang init <name>`.",
            project.display()
        ))
    })?;
    Film::from_json(&text).map_err(|e| {
        CliError::Usage(format!(
            "`{}` is not a valid film document: {e}",
            project.display()
        ))
    })
}

pub fn save(film: &Film, project: &Path) -> Result<(), CliError> {
    write_all(film, project, false)
}

/// Write via a temporary file and a rename.
///
/// An agent editing a film must never be able to leave a half-written
/// document behind: a crash between truncating and writing would destroy a cut
/// that took a hundred decisions to assemble. The rename is the atomic step,
/// so the old file survives until the new one is complete on disk.
pub fn save_atomic(film: &Film, project: &Path) -> Result<(), CliError> {
    write_all(film, project, true)
}

fn write_all(film: &Film, project: &Path, atomic: bool) -> Result<(), CliError> {
    let text = film.to_json()?;
    if let Some(p) = project.parent() {
        if !p.as_os_str().is_empty() {
            std::fs::create_dir_all(p)?;
        }
    }
    if !atomic {
        std::fs::write(project, format!("{text}\n"))?;
        return Ok(());
    }
    let tmp = project.with_extension("film.tmp");
    std::fs::write(&tmp, format!("{text}\n"))?;
    // Windows will not clobber an existing file with rename, so the target has
    // to move out of the way first. The temp file is the only thing at risk.
    if project.exists() {
        let old = project.with_extension("film.bak");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(project, &old)?;
        match std::fs::rename(&tmp, project) {
            Ok(()) => {
                let _ = std::fs::remove_file(&old);
            }
            Err(e) => {
                // Put the original back rather than leaving nothing behind.
                let _ = std::fs::rename(&old, project);
                return Err(CliError::External(format!(
                    "could not install `{}`: {e}",
                    project.display()
                )));
            }
        }
    } else {
        std::fs::rename(&tmp, project)?;
    }
    Ok(())
}

/// Store a path relative to the project when it lives inside it.
///
/// An absolute path that is genuinely outside the project (a shared library
/// drive, say) is kept as-is rather than mangled into a useless `../../..`.
pub fn relativize(root: &Path, path: &Path) -> String {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let root_abs = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    match abs.strip_prefix(&root_abs) {
        Ok(rel) => rel.display().to_string().replace('\\', "/"),
        Err(_) => path.display().to_string(),
    }
}

/// A work directory for sidecars: the ASS file, contact sheets, probes.
pub fn workdir(root: &Path) -> PathBuf {
    root.join(".film-lang")
}

pub fn next_id<T, F: Fn(&T) -> &str>(items: &[T], prefix: &str, f: F) -> String {
    let mut n = 1;
    loop {
        let candidate = format!("{prefix}{n}");
        if !items.iter().any(|i| f(i) == candidate) {
            return candidate;
        }
        n += 1;
    }
}
