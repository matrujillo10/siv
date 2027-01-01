//! Resolve local verifier inputs once by the same rules for snapshot checks
//! and subprocess argv. Ordinary literal arguments must keep their spelling.
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// Extractor programs use PATH or the child cwd. Formal programs with
/// explicit paths and both kinds of script arguments try their package first.
#[derive(Clone, Copy)]
pub enum VerifierPart<'a> {
    ExtractorProgram,
    FormalProgram(&'a Path),
    ExtractorArg(&'a Path),
    FormalArg(&'a Path),
}

pub struct ResolvedPart {
    /// The actual argv entry, including any package-local script rewrite.
    pub value: OsString,
    /// Local input to validate in a Git snapshot, even for a relative
    /// directory passed through unchanged. Bare programs and literals have none.
    pub input: Option<PathBuf>,
}

impl VerifierPart<'_> {
    pub fn resolve(self, root: &Path, value: &str) -> ResolvedPart {
        let arg = Path::new(value);
        let program = matches!(self, Self::ExtractorProgram | Self::FormalProgram(_));
        if value.is_empty() || (program && arg.components().count() == 1) {
            return ResolvedPart {
                value: value.into(),
                input: None,
            };
        }
        let package = match self {
            Self::ExtractorProgram => None,
            Self::ExtractorArg(p) | Self::FormalProgram(p) | Self::FormalArg(p) => Some(p),
        };
        let local = root.join(arg);
        let formal = matches!(self, Self::FormalProgram(_) | Self::FormalArg(_));
        let file = package
            .map(|p| p.join(arg))
            .filter(|p| p.is_file())
            .or_else(|| (formal && local.is_file()).then(|| local.clone()));
        if let Some(file) = file {
            return ResolvedPart {
                value: file
                    .canonicalize()
                    .unwrap_or_else(|_| file.clone())
                    .into_os_string(),
                input: Some(file),
            };
        }
        // A directory is read relative to the verifier cwd, even when there
        // is a directory with the same name in the package. Include dangling
        // links so a missing target cannot turn a local input into a literal.
        let input = program
            || arg.is_absolute()
            || arg.components().any(|p| p == Component::ParentDir)
            || local.symlink_metadata().is_ok();
        ResolvedPart {
            value: value.into(),
            input: input.then_some(local),
        }
    }
}
