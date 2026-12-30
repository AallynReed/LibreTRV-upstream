//! The releases of the client that players start (`launcher.client.folder`), as the launcher takes
//! them: a signed list for each system, `client-<system>.json`, and the files under `objects/` by
//! their SHA-256. [`install`] holds an unpacked release against its key and puts it into the folder
//! that `crate::web::client` serves.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const SYSTEMS: [&str; 2] = ["windows-x86_64", "linux-x86_64"];

const LIST_MAX: u64 = 1024 * 1024;
/// Far over any client's program.
const FILE_MAX: u64 = 1024 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ReleaseError {
    #[error("{0}: {1}")]
    Io(PathBuf, #[source] io::Error),
    #[error("{0} is no list of a release: {1}")]
    List(String, &'static str),
    #[error("{0} is not signed with launcher.client.key")]
    Unsigned(String),
    #[error("{0} is not as its list says")]
    File(String),
    #[error("the lists are of two versions, {0} and {1}")]
    Versions(String, String),
    #[error("{0} is older than {1}, which players have: launchers never go back")]
    Older(String, String),
    #[error("GitHub's answer names no release with a client.tar")]
    Nothing,
}

#[derive(Debug, Clone, Deserialize)]
struct Listed {
    path: String,
    size: u64,
    sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Release {
    version: String,
    files: Vec<Listed>,
    #[serde(default)]
    signature: String,
}

/// The file that the list of `system` is in.
pub fn list_name(system: &str) -> String {
    format!("client-{system}.json")
}

/// Where the file of `sha256` is below the folder.
pub fn object(sha256: &str) -> String {
    format!("objects/{}/{sha256}", &sha256[..2])
}

/// Whether `text` is a SHA-256 as the lists write it.
pub fn is_sha256(text: &str) -> bool {
    let digit = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
    text.len() == 64 && text.bytes().all(digit)
}

/// A version as something to compare: numbers with dots, `2026.12.29.2`.
fn number(version: &str) -> Option<Vec<u32>> {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let parts = version.split('.');
    let parts = parts.map(|part| digits(part).then(|| part.parse().ok())?);
    parts.collect::<Option<_>>().filter(|_| version.len() <= 40)
}

fn at<T>(path: &Path, done: io::Result<T>) -> Result<T, ReleaseError> {
    done.map_err(|error| ReleaseError::Io(path.to_owned(), error))
}

impl Release {
    /// The release that `bytes` list for `system`.
    fn read(bytes: &[u8], system: &str) -> Result<Self, ReleaseError> {
        let wrong = |why| ReleaseError::List(list_name(system), why);
        let release: Self = serde_json::from_slice(bytes).map_err(|_| wrong("it does not read"))?;
        if number(&release.version).is_none() {
            return Err(wrong("its version is not numbers with dots"));
        }
        let fits = |file: &Listed| {
            is_sha256(&file.sha256)
                && file.size <= FILE_MAX
                && !file.path.contains(|c: char| c.is_control())
        };
        if release.files.is_empty() || !release.files.iter().all(fits) {
            return Err(wrong("a file of it has no place, size or SHA-256"));
        }
        Ok(release)
    }

    /// What its signature is over.
    fn signed_text(&self, system: &str) -> String {
        let mut files: Vec<&Listed> = self.files.iter().collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let lines = files.iter();
        let lines = lines.map(|file| format!("{} {} {}\n", file.size, file.sha256, file.path));
        let lines: String = lines.collect();
        format!("LibreTRV-client {system} {}\n{lines}", self.version)
    }

    fn is_signed(&self, system: &str, key: &str) -> bool {
        let mut public = [0; 32];
        let mut signature = [0; 64];
        hex::decode_to_slice(key, &mut public).is_ok()
            && hex::decode_to_slice(&self.signature, &mut signature).is_ok()
            && VerifyingKey::from_bytes(&public).is_ok_and(|public| {
                let text = self.signed_text(system);
                let signature = Signature::from_bytes(&signature);
                public.verify_strict(text.as_bytes(), &signature).is_ok()
            })
    }
}

/// The list of `system` in `folder` and its bytes; `None` when there is none.
fn list_in(folder: &Path, system: &str) -> Result<Option<(Release, Vec<u8>)>, ReleaseError> {
    let path = folder.join(list_name(system));
    let mut bytes = Vec::new();
    match File::open(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        file => at(
            &path,
            file.and_then(|file| file.take(LIST_MAX).read_to_end(&mut bytes)),
        )?,
    };
    Ok(Some((Release::read(&bytes, system)?, bytes)))
}

/// Copies the file at `from` to `to` whole or not at all; its size and SHA-256.
fn copy(from: &Path, to: &Path) -> io::Result<(u64, String)> {
    let new = to.with_extension(format!("new{}", std::process::id()));
    if let Some(folder) = to.parent() {
        fs::create_dir_all(folder)?;
    }
    let copied = (|| {
        let (mut source, mut target) = (File::open(from)?.take(FILE_MAX + 1), File::create(&new)?);
        let (mut hash, mut size, mut part) = (Sha256::new(), 0, vec![0; 1 << 16]);
        loop {
            let read = source.read(&mut part)?;
            if read == 0 {
                break;
            }
            hash.update(&part[..read]);
            target.write_all(&part[..read])?;
            size += read as u64;
        }
        target.sync_all()?;
        Ok((size, hex::encode(hash.finalize())))
    })();
    let moved = copied.and_then(|done| fs::rename(&new, to).map(|()| done));
    moved.inspect_err(|_| {
        let _ = fs::remove_file(&new);
    })
}

/// Puts the unpacked release `from` into the served folder `into` when `key` signed it, and gives
/// its version. The files go first and the lists last, so that no player sees half of one. The
/// files of the release before stay for those who are fetching it; older ones go.
pub fn install(from: &Path, into: &Path, key: &str) -> Result<String, ReleaseError> {
    let (mut lists, mut kept) = (Vec::new(), BTreeSet::new());
    for system in SYSTEMS {
        let name = list_name(system);
        let (release, bytes) =
            list_in(from, system)?.ok_or(ReleaseError::List(name.clone(), "it is missing"))?;
        if !release.is_signed(system, key) {
            return Err(ReleaseError::Unsigned(name));
        }
        if let Some((before, _)) = list_in(into, system)? {
            if number(&release.version) < number(&before.version) {
                return Err(ReleaseError::Older(release.version, before.version));
            }
            kept.extend(before.files.into_iter().map(|file| file.sha256));
        }
        lists.push((name, release, bytes));
    }
    let version = lists[0].1.version.clone();
    if let Some((_, other, _)) = lists.iter().find(|(_, other, _)| other.version != version) {
        return Err(ReleaseError::Versions(version, other.version.clone()));
    }
    for file in lists.iter().flat_map(|(_, release, _)| &release.files) {
        let place = object(&file.sha256);
        let (source, target) = (from.join(&place), into.join(&place));
        let done = at(&source, copy(&source, &target))?;
        if done != (file.size, file.sha256.clone()) {
            let _ = fs::remove_file(&target);
            return Err(ReleaseError::File(file.path.clone()));
        }
        // The launcher holds what it unpacks against the list, so this one needs no check.
        let packed = format!("{place}.packed");
        if from.join(&packed).is_file() {
            at(&source, copy(&from.join(&packed), &into.join(&packed)))?;
        }
        kept.insert(file.sha256.clone());
    }
    for (name, _, bytes) in &lists {
        let (path, new) = (into.join(name), into.join(format!("{name}.new")));
        at(
            &path,
            fs::write(&new, bytes).and_then(|()| fs::rename(&new, &path)),
        )?;
    }
    sweep(&into.join("objects"), &kept);
    Ok(version)
}

/// Removes the files below `objects` that `kept` does not name.
fn sweep(objects: &Path, kept: &BTreeSet<String>) {
    let inside = |folder: &Path| fs::read_dir(folder).into_iter().flatten().flatten();
    for file in inside(objects).flat_map(|folder| inside(&folder.path())) {
        let name = file.file_name();
        let name = name.to_str().unwrap_or_default();
        if !kept.contains(name.strip_suffix(".packed").unwrap_or(name)) {
            let _ = fs::remove_file(file.path());
        }
    }
}

/// The version and the address of the `client.tar` of the release in `answer`, GitHub's to
/// `/releases/latest`.
pub fn newest(answer: &str) -> Result<(String, String), ReleaseError> {
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        url: String,
    }
    #[derive(Deserialize)]
    struct Latest {
        tag_name: String,
        assets: Vec<Asset>,
    }
    let latest: Latest = serde_json::from_str(answer).map_err(|_| ReleaseError::Nothing)?;
    let tar = (latest.assets.into_iter()).find(|asset| asset.name == "client.tar");
    let tar = tar.filter(|_| number(&latest.tag_name).is_some());
    let tar = tar.filter(|tar| tar.url.starts_with("https://api.github.com/"));
    tar.map(|tar| (latest.tag_name, tar.url))
        .ok_or(ReleaseError::Nothing)
}

#[cfg(test)]
pub(crate) mod tests {
    use ed25519_dalek::{Signer, SigningKey};

    use super::*;

    /// An unpacked release of `version` signed with the key made of `seed`, its program holding
    /// `program`; the public key.
    pub(crate) fn make(folder: &Path, version: &str, seed: u8, program: &str) -> String {
        let key = SigningKey::from_bytes(&[seed; 32]);
        for system in SYSTEMS {
            let sha256 = hex::encode(Sha256::digest(program));
            let place = folder.join(object(&sha256));
            fs::create_dir_all(place.parent().unwrap()).unwrap();
            fs::write(&place, program).unwrap();
            let size = program.len() as u64;
            let path = "opentrv.exe".to_owned();
            let mut release = Release {
                version: version.to_owned(),
                files: vec![Listed { path, size, sha256 }],
                signature: String::new(),
            };
            let signature = key.sign(release.signed_text(system).as_bytes());
            release.signature = hex::encode(signature.to_bytes());
            let file = &release.files[0];
            let list = serde_json::json!({
                "version": release.version,
                "files": [{"path": file.path, "size": file.size, "sha256": file.sha256}],
                "signature": release.signature,
            });
            fs::write(folder.join(list_name(system)), list.to_string()).unwrap();
        }
        hex::encode(key.verifying_key().to_bytes())
    }

    #[test]
    fn a_release_is_served_only_when_it_is_signed_and_whole() {
        let all = tempfile::tempdir().unwrap();
        let folder = |name: &str| all.path().join(name);
        let (into, first) = (folder("served"), folder("1"));
        let key = make(&first, "2026.12.29", 1, "one");
        assert_eq!(install(&first, &into, &key).unwrap(), "2026.12.29");
        let held = |program: &str| {
            let sha256 = hex::encode(Sha256::digest(program));
            into.join(object(&sha256)).is_file()
        };
        assert!(held("one"));

        make(&folder("other"), "2026.12.30", 2, "forged");
        let refused = install(&folder("other"), &into, &key);
        assert!(matches!(refused, Err(ReleaseError::Unsigned(_))));
        make(&folder("cut"), "2026.12.30", 1, "whole");
        let cut = folder("cut").join(object(&hex::encode(Sha256::digest("whole"))));
        fs::write(cut, "who").unwrap();
        let refused = install(&folder("cut"), &into, &key);
        assert!(matches!(refused, Err(ReleaseError::File(_))));
        assert!(!held("forged") && !held("whole"));

        // The release before the newest stays for who is fetching it, the ones before go.
        make(&folder("2"), "2026.12.29.2", 1, "two");
        make(&folder("3"), "2026.12.30", 1, "three");
        install(&folder("2"), &into, &key).unwrap();
        assert!(held("one") && held("two"));
        install(&folder("3"), &into, &key).unwrap();
        assert!(!held("one") && held("two") && held("three"));
        let back = install(&first, &into, &key);
        assert!(matches!(back, Err(ReleaseError::Older(..))));
    }

    /// A release that OpenTRV's own `tools/release.py` signed, as the launcher's tests have it.
    #[test]
    fn a_release_reads_as_its_maker_signs_it() {
        const KEY: &str = "1a2b939197083e022744441911bf1f84df29be24ec82d6665cdccf3e466f03b9";
        let list = r#"{"version": "2026.12.29.2", "files": [
            {"path": "TERMS.txt", "size": 6,
             "sha256": "2da4c41ab9e5822edc730c75efd88a69bffce9994fd90cfd8252b96f29fb7d7c"},
            {"path": "deep/ü b.txt", "size": 1,
             "sha256": "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"},
            {"path": "opentrv", "size": 7,
             "sha256": "1310ca2c8932dbd118668bd97442558a3e1f546b5e15c69699dfbd6024f548d8"}],
            "signature": "81e4be16352b70e512cc119c5e422870d21b2ee1ec800f38d8b7617039fd0e86df5d3fde60bf35379b2c64f18d9cd8f2e32fa9f0c17ecac749ded566f5f4690f"}"#;
        let release = Release::read(list.as_bytes(), "linux-x86_64").unwrap();
        assert!(release.is_signed("linux-x86_64", KEY));
        assert!(!release.is_signed("windows-x86_64", KEY));
    }

    #[test]
    fn the_newest_release_is_read_from_githubs_answer() {
        let answer = |tag: &str, name: &str| {
            let url = "https://api.github.com/repos/a/b/releases/assets/7";
            format!(
                r#"{{"tag_name":"{tag}","assets":[{{"url":"x","name":"y"}},{{"url":"{url}","name":"{name}"}}]}}"#
            )
        };
        let (version, url) = newest(&answer("2026.12.29", "client.tar")).unwrap();
        assert!(version == "2026.12.29" && url.ends_with("/assets/7"));
        assert!(newest(&answer("2026.12.29", "other.tar")).is_err());
        assert!(newest(&answer("v1", "client.tar")).is_err() && newest("{}").is_err());
    }
}
