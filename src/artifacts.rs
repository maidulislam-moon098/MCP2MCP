use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub const CHUNK: usize = 256 * 1024;
pub const MAX_OBJECT: u64 = 1024 * 1024 * 1024;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub digest: String,
    pub size: u64,
    pub chunks: Vec<Chunk>,
    pub name: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Chunk {
    pub digest: String,
    pub size: usize,
}
#[derive(Clone)]
pub struct Artifacts {
    pub root: PathBuf,
}
pub fn valid_digest(d: &str) -> bool {
    d.len() == 64
        && d.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
impl Artifacts {
    pub fn new(dir: &Path) -> Result<Self> {
        let root = dir.join("artifacts");
        for sub in ["chunks", "manifests", "tmp"] {
            fs::create_dir_all(root.join(sub))?;
        }
        Ok(Self { root })
    }
    fn write_atomic(&self, path: &Path, data: &[u8]) -> Result<()> {
        if path.exists() {
            return Ok(());
        }
        let tmp = self.root.join("tmp").join(crate::model::id());
        let mut file = File::create(&tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
        fs::rename(tmp, path)?;
        Ok(())
    }
    pub fn import(&self, path: &Path) -> Result<Manifest> {
        let mut input = File::open(path)?;
        let size = input.metadata()?.len();
        ensure!(size <= MAX_OBJECT, "artifact exceeds 1 GiB limit");
        let mut hash = blake3::Hasher::new();
        let mut chunks = Vec::new();
        let mut total = 0;
        loop {
            let mut buffer = vec![0; CHUNK];
            let mut count = 0;
            while count < CHUNK {
                let n = input.read(&mut buffer[count..])?;
                if n == 0 {
                    break;
                }
                count += n;
            }
            if count == 0 {
                break;
            }
            buffer.truncate(count);
            total += count as u64;
            ensure!(total <= MAX_OBJECT, "artifact grew beyond size limit");
            hash.update(&buffer);
            let digest = blake3::hash(&buffer).to_hex().to_string();
            self.write_atomic(&self.root.join("chunks").join(&digest), &buffer)?;
            chunks.push(Chunk {
                digest,
                size: count,
            });
        }
        let manifest = Manifest {
            digest: hash.finalize().to_hex().to_string(),
            size: total,
            chunks,
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        };
        self.save_manifest(&manifest)?;
        Ok(manifest)
    }
    pub fn save_manifest(&self, m: &Manifest) -> Result<()> {
        ensure!(
            valid_digest(&m.digest) && m.size <= MAX_OBJECT && m.chunks.len() <= 4096,
            "invalid artifact manifest"
        );
        ensure!(
            m.chunks
                .iter()
                .all(|c| valid_digest(&c.digest) && c.size > 0 && c.size <= CHUNK),
            "invalid artifact chunks"
        );
        ensure!(
            m.chunks.iter().map(|c| c.size as u64).sum::<u64>() == m.size,
            "manifest size mismatch"
        );
        let path = self.root.join("manifests").join(&m.digest);
        if path.exists() {
            let old = self.manifest(&m.digest)?;
            ensure!(
                old.size == m.size
                    && serde_json::to_value(old.chunks)? == serde_json::to_value(&m.chunks)?,
                "conflicting artifact manifest"
            );
        }
        self.write_atomic(&path, &serde_json::to_vec(m)?)
    }
    pub fn manifest(&self, digest: &str) -> Result<Manifest> {
        ensure!(valid_digest(digest), "invalid artifact digest");
        Ok(serde_json::from_slice(&fs::read(
            self.root.join("manifests").join(digest),
        )?)?)
    }
    pub fn chunk(&self, digest: &str) -> Result<Vec<u8>> {
        ensure!(valid_digest(digest), "invalid chunk digest");
        let bytes = fs::read(self.root.join("chunks").join(digest))?;
        ensure!(
            bytes.len() <= CHUNK && blake3::hash(&bytes).to_hex().as_str() == digest,
            "corrupt artifact chunk"
        );
        Ok(bytes)
    }
    pub fn put_chunk(&self, c: &Chunk, bytes: &[u8]) -> Result<()> {
        ensure!(
            bytes.len() == c.size && blake3::hash(bytes).to_hex().as_str() == c.digest,
            "chunk integrity mismatch"
        );
        let path = self.root.join("chunks").join(&c.digest);
        if path.exists() && self.chunk(&c.digest).is_err() {
            fs::remove_file(&path)?;
        }
        self.write_atomic(&path, bytes)
    }
    pub fn verify(&self, m: &Manifest) -> Result<()> {
        let mut hash = blake3::Hasher::new();
        for c in &m.chunks {
            let bytes = self.chunk(&c.digest)?;
            ensure!(bytes.len() == c.size, "chunk length mismatch");
            hash.update(&bytes);
        }
        ensure!(
            hash.finalize().to_hex().as_str() == m.digest,
            "artifact integrity mismatch"
        );
        Ok(())
    }
    pub fn export(&self, digest: &str, path: &Path) -> Result<()> {
        let m = self.manifest(digest)?;
        self.verify(&m)?;
        ensure!(!path.exists(), "destination exists; refusing to overwrite");
        let parent = path
            .parent()
            .context("destination requires a parent directory")?;
        ensure!(parent.is_dir(), "destination directory does not exist");
        let tmp = parent.join(format!(".fabric-{}.tmp", crate::model::id()));
        let mut output = File::create(&tmp)?;
        for c in &m.chunks {
            output.write_all(&self.chunk(&c.digest)?)?;
        }
        output.sync_all()?;
        // Hard-link provides no-clobber publication on both Unix and Windows.
        let result = fs::hard_link(&tmp, path);
        let _ = fs::remove_file(tmp);
        result?;
        Ok(())
    }
    pub fn usage(&self) -> Result<u64> {
        let mut bytes = 0;
        for item in fs::read_dir(self.root.join("chunks"))? {
            bytes += item?.metadata()?.len();
        }
        Ok(bytes)
    }
    pub fn gc(&self, pinned: &std::collections::HashSet<String>) -> Result<usize> {
        let mut keep = std::collections::HashSet::new();
        for digest in pinned {
            if let Ok(m) = self.manifest(digest) {
                keep.extend(m.chunks.into_iter().map(|c| c.digest));
            }
        }
        let mut removed = 0;
        for item in fs::read_dir(self.root.join("manifests"))? {
            let item = item?;
            if !pinned.contains(&item.file_name().to_string_lossy().to_string())
                && item
                    .metadata()?
                    .modified()?
                    .elapsed()
                    .unwrap_or_default()
                    .as_secs()
                    > 86400
            {
                fs::remove_file(item.path())?;
                removed += 1;
            } else if let Ok(m) = self.manifest(&item.file_name().to_string_lossy()) {
                keep.extend(m.chunks.into_iter().map(|c| c.digest));
            }
        }
        for item in fs::read_dir(self.root.join("chunks"))? {
            let item = item?;
            if !keep.contains(&item.file_name().to_string_lossy().to_string())
                && item
                    .metadata()?
                    .modified()?
                    .elapsed()
                    .unwrap_or_default()
                    .as_secs()
                    > 86400
            {
                fs::remove_file(item.path())?;
            }
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_corruption_and_exports_without_clobbering() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cas = Artifacts::new(dir.path())?;
        let input = dir.path().join("input.bin");
        let bytes = vec![42; CHUNK + 7];
        fs::write(&input, &bytes)?;
        let manifest = cas.import(&input)?;
        assert_eq!(manifest.chunks.len(), 2);
        cas.verify(&manifest)?;
        assert!(cas.put_chunk(&manifest.chunks[0], b"incorrect").is_err());
        fs::write(
            cas.root.join("chunks").join(&manifest.chunks[0].digest),
            b"corrupt",
        )?;
        assert!(cas.verify(&manifest).is_err());
        cas.put_chunk(&manifest.chunks[0], &bytes[..CHUNK])?;
        let output = dir.path().join("output.bin");
        cas.export(&manifest.digest, &output)?;
        assert_eq!(fs::read(&output)?, bytes);
        assert!(cas.export(&manifest.digest, &output).is_err());
        let mut invalid = manifest;
        invalid.size += 1;
        assert!(cas.save_manifest(&invalid).is_err());
        Ok(())
    }
}
