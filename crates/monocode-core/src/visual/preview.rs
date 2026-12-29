//! Read-only desktop previews. This module is never exposed to QuickJS.
use crate::{accounts::Profile, provider::Kind};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

mod archive;
mod blend;
mod blend_mesh;
pub use archive::Archive;
pub use blend_mesh::blend_mesh;
mod mesh;
pub use blend::blend_thumbnail;
pub use mesh::mesh;
#[cfg(test)]
mod tests;

const INVALID: &str = "Dosya bu projenin veya sohbetin dışında.";
const MISSING: &str = "Dosya bulunamadı veya okunamıyor.";

/// Only native session state can establish the scope. A visual program can
/// request a file by name but cannot grant access to any additional location.
#[derive(Clone, PartialEq, Eq)]
pub struct Scope {
    project: PathBuf,
    generated: Option<PathBuf>,
    attached: Arc<[PathBuf]>,
    photo_only: bool,
}

impl Scope {
    pub fn new(project: &Path, account: &Profile, attached: Arc<[PathBuf]>) -> Self {
        Self {
            project: crate::scm::expand_home(project),
            generated: account
                .home(Kind::Codex)
                .ok()
                .filter(|p| p.is_absolute())
                .map(|p| p.join("generated_images")),
            attached,
            photo_only: false,
        }
    }

    /// Exact regular photo from a persisted attachment manifest. It must
    /// never grant a project root or a directory of sibling files.
    pub fn photo(path: &Path) -> Self {
        Self {
            project: PathBuf::new(),
            generated: None,
            attached: Arc::from([path.to_owned()]),
            photo_only: true,
        }
    }

    /// Only call on a background thread. Neither a remote workspace nor a
    /// filesystem root can grant local file access through a visual.
    pub fn resolve(&self, name: &str) -> Result<PathBuf, &'static str> {
        super::validate_file_reference(name).map_err(|_| INVALID)?;
        if self.photo_only {
            let path = Path::new(name);
            if !path.is_absolute()
                || self.attached.first().is_none_or(|p| p != path)
                || crate::composer::image_mime(path).is_none()
                || !path.symlink_metadata().is_ok_and(|m| m.is_file())
            {
                return Err(INVALID);
            }
            let path = path.canonicalize().map_err(|_| MISSING)?;
            if crate::composer::image_mime(&path).is_none() {
                return Err(INVALID);
            }
            return Ok(path);
        }
        let root = &self.project;
        if !root.is_absolute()
            || root.parent().is_none()
            || crate::remote::parse_remote_path(&root.to_string_lossy()).is_some()
        {
            return Err(INVALID);
        }
        let candidate = root.join(crate::scm::expand_home(Path::new(name)));
        let project = root.canonicalize().map_err(|_| MISSING)?;
        if project.parent().is_none() {
            return Err(INVALID);
        }
        // Don't probe arbitrary absolute paths. Both spellings of a project
        // symlink are legal but the target must remain inside the same root.
        let generated = self.generated.as_ref().filter(|dir| {
            candidate.starts_with(dir) && crate::composer::image_mime(&candidate).is_some()
        });
        let allowed = if let Some(folder) = generated {
            folder.canonicalize().map_err(|_| MISSING)?
        } else if candidate.starts_with(root) || candidate.starts_with(&project) {
            project
        } else if self.attached.contains(&candidate) {
            // Grant only the exact regular file from the attachment manifest.
            // A replacement symlink cannot turn it into a grant to a sibling.
            if !candidate.symlink_metadata().map_err(|_| MISSING)?.is_file() {
                return Err(INVALID);
            }
            candidate
                .parent()
                .ok_or(INVALID)?
                .canonicalize()
                .map_err(|_| MISSING)?
        } else {
            return Err(INVALID);
        };
        let path = candidate.canonicalize().map_err(|_| MISSING)?;
        let relative = path.strip_prefix(&allowed).map_err(|_| INVALID)?;
        if generated.is_some() && crate::composer::image_mime(&path).is_none() {
            return Err(INVALID);
        }
        if relative
            .components()
            .any(|c| sensitive(&c.as_os_str().to_string_lossy()))
        {
            return Err(INVALID);
        }
        if !path.is_file() {
            return Err(MISSING);
        }
        // A .key may be a private key. Only pass an archived Keynote document
        // to the document previewer, never its textual namesake.
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("key"))
        {
            let mut header = [0u8; 4];
            std::fs::File::open(&path)
                .and_then(|mut f| f.read_exact(&mut header))
                .map_err(|_| INVALID)?;
            if header != *b"PK\x03\x04" {
                return Err(INVALID);
            }
        }
        Ok(path)
    }
}

fn sensitive(part: &str) -> bool {
    let name = part.to_ascii_lowercase();
    matches!(
        name.as_str(),
        ".git"
            | ".ssh"
            | ".gnupg"
            | ".aws"
            | ".azure"
            | ".kube"
            | ".codex"
            | ".config"
            | ".netrc"
            | ".npmrc"
            | ".pypirc"
            | "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
            | "auth.json"
            | "credentials.json"
            | ".env"
    ) || name.ends_with(".db.threads")
        || name.starts_with(".env.")
        || name.ends_with(".pem")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
}
