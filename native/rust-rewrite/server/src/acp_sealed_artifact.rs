//! Linux-only byte integrity primitive for a future disposable ACP supervisor.
//!
//! This proves that one retained kernel object contains the independently
//! expected bytes. It does not authorize execution, check dependencies, or
//! supply any launch proof, runtime isolation, or egress policy.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::PermissionsExt,
};

use rustix::{
    fs::{MemfdFlags, SealFlags, fcntl_add_seals, fcntl_get_seals, memfd_create},
    io::{FdFlags, fcntl_getfd},
};
use sha2::{Digest, Sha256};

/// Bound each staged object before allocating any kernel storage.
pub const MAX_SEALED_ARTIFACT_BYTES: usize = 64 * 1024 * 1024;

const REQUIRED_SEALS: SealFlags = SealFlags::WRITE
    .union(SealFlags::GROW)
    .union(SealFlags::SHRINK)
    .union(SealFlags::EXEC)
    .union(SealFlags::SEAL);

#[derive(Debug)]
pub enum ArtifactError {
    InvalidSize,
    MissingDigest,
    DigestMismatch,
    Kernel(io::Error),
    RetentionFailed,
}

impl std::fmt::Display for ArtifactError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::InvalidSize => "ACP artifact size is outside the approved staging range.",
            Self::MissingDigest => "ACP artifact staging requires an expected digest.",
            Self::DigestMismatch => "Sealed ACP artifact does not match the expected digest.",
            Self::Kernel(_) => "Kernel could not stage a sealed non-executable ACP artifact.",
            Self::RetentionFailed => "Kernel did not retain the required ACP artifact properties.",
        })
    }
}

impl std::error::Error for ArtifactError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Kernel(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ArtifactError {
    fn from(error: io::Error) -> Self {
        Self::Kernel(error)
    }
}

impl From<rustix::io::Errno> for ArtifactError {
    fn from(error: rustix::io::Errno) -> Self {
        Self::Kernel(error.into())
    }
}

/// Opaque owner of one immutable, non-executable descriptor. No path or
/// descriptor can be supplied by the caller or exported by this API.
pub struct SealedAcpArtifact {
    file: File,
    digest: [u8; 32],
    size: u64,
}

impl SealedAcpArtifact {
    /// Stage bytes already held by the supervisor. The expected digest must
    /// be selected independently of those bytes by the caller. This is not
    /// a signature verifier. Unsupported kernel properties fail closed.
    pub fn stage(bytes: &[u8], expected_digest: [u8; 32]) -> Result<Self, ArtifactError> {
        let size = checked_size(bytes.len())?;
        if expected_digest == [0; 32] {
            return Err(ArtifactError::MissingDigest);
        }

        let mut file = File::from(memfd_create(
            "t3-acp-artifact",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING | MemfdFlags::NOEXEC_SEAL,
        )?);
        file.write_all(bytes)?;
        fcntl_add_seals(&file, REQUIRED_SEALS)?;
        let mut artifact = Self {
            file,
            size,
            digest: expected_digest,
        };
        artifact.verify_retained()?;

        // Hash the object after the kernel makes it immutable, not the
        // input slice. Read at most the approved size plus one sentinel.
        artifact.file.seek(SeekFrom::Start(0))?;
        let mut reader = (&mut artifact.file).take(size + 1);
        let mut buffer = [0; 8192];
        let mut hash = Sha256::new();
        let mut read = 0;
        loop {
            let count = reader.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hash.update(&buffer[..count]);
            read += count as u64;
        }
        if read != size {
            return Err(ArtifactError::RetentionFailed);
        }
        let digest: [u8; 32] = hash.finalize().into();
        if digest != expected_digest {
            return Err(ArtifactError::DigestMismatch);
        }
        artifact.file.seek(SeekFrom::Start(0))?;
        Ok(artifact)
    }

    pub const fn digest(&self) -> [u8; 32] {
        self.digest
    }

    /// Recheck the exact retained descriptor without opening a path.
    /// Seals prevent later content or length changes after digest verification.
    pub fn verify_retained(&self) -> Result<(), ArtifactError> {
        let metadata = self.file.metadata()?;
        if metadata.len() != self.size
            || metadata.permissions().mode() & 0o111 != 0
            || !fcntl_get_seals(&self.file)?.contains(REQUIRED_SEALS)
            || !fcntl_getfd(&self.file)?.contains(FdFlags::CLOEXEC)
        {
            return Err(ArtifactError::RetentionFailed);
        }
        Ok(())
    }
}

fn checked_size(size: usize) -> Result<u64, ArtifactError> {
    if !(1..=MAX_SEALED_ARTIFACT_BYTES).contains(&size) {
        return Err(ArtifactError::InvalidSize);
    }
    Ok(size as u64)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::FileExt;

    use super::*;

    const INERT_BYTES: &[u8] = b"generated inert bytes, not an executable";

    #[test]
    fn sealed_acp_artifact_confirms_kernel_seals_and_retained_identity() {
        let mut source = INERT_BYTES.to_vec();
        let expected = Sha256::digest(&source).into();
        let sealed = SealedAcpArtifact::stage(&source, expected).unwrap();
        source.fill(0);
        assert_eq!(sealed.digest(), expected);
        assert!(sealed.verify_retained().is_ok());

        assert!(sealed.file.write_at(b"x", 0).is_err());
        assert!(sealed.file.set_len(1).is_err());
        assert!(sealed.file.set_len(INERT_BYTES.len() as u64 + 1).is_err());
        assert!(fcntl_add_seals(&sealed.file, SealFlags::FUTURE_WRITE).is_err());
        let executable_permissions = std::fs::Permissions::from_mode(0o700);
        assert!(sealed.file.set_permissions(executable_permissions).is_err());

        let mut retained = [0; INERT_BYTES.len()];
        sealed.file.read_exact_at(&mut retained, 0).unwrap();
        assert_eq!(retained, INERT_BYTES);
        assert!(sealed.verify_retained().is_ok());
    }

    #[test]
    fn sealed_acp_artifact_rejects_a_different_digest() {
        let wrong = Sha256::digest(b"different inert artifact").into();
        assert!(matches!(
            SealedAcpArtifact::stage(INERT_BYTES, wrong),
            Err(ArtifactError::DigestMismatch)
        ));
    }

    #[test]
    fn sealed_acp_artifact_rejects_empty_oversized_and_missing_digest() {
        assert!(matches!(
            SealedAcpArtifact::stage(&[], [1; 32]),
            Err(ArtifactError::InvalidSize)
        ));
        assert!(matches!(
            checked_size(MAX_SEALED_ARTIFACT_BYTES + 1),
            Err(ArtifactError::InvalidSize)
        ));
        assert!(matches!(
            SealedAcpArtifact::stage(INERT_BYTES, [0; 32]),
            Err(ArtifactError::MissingDigest)
        ));
    }
}
