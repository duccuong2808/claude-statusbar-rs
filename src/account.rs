//! Which claude.ai account is signed in, so that one account's quota is never shown for another.
//! Claude Code's stdin does not say; its state file `.claude.json` does (`oauthAccount`). That
//! field is undocumented, so a file without it simply means "unknown".

use std::fs::File;
use std::io::{BufReader, Seek, SeekFrom};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use memchr::memmem::Finder;
use serde::Deserialize;

use crate::gitcache::fnv1a64;

/// The login a render runs under. Both fields are hashes: nothing that names the user is kept.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Login {
    /// `$CLAUDE_CONFIG_DIR`, when set. Each such directory has a login of its own.
    pub config_dir: Option<u64>,
    /// Account and organization; `None` when unknown (signed out, an API key, no state file).
    pub account: Option<u64>,
}

/// The current login, read from `$CLAUDE_CONFIG_DIR/.claude.json`, else `<home>/.claude.json`.
pub fn current(home: &Path) -> Login {
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty());
    let dir = config_dir
        .as_ref()
        .map_or_else(|| home.to_path_buf(), PathBuf::from);
    Login {
        config_dir: config_dir.map(|d| fnv1a64(&d.to_string_lossy())),
        account: read_account(&dir.join(".claude.json")),
    }
}

#[derive(Deserialize)]
struct OauthAccount {
    #[serde(rename = "accountUuid")]
    account: String,
    /// One account has separate limits in each organization.
    #[serde(rename = "organizationUuid")]
    organization: Option<String>,
}

const KEY: &[u8] = b"\"oauthAccount\"";
const CHUNK: usize = 64 * 1024;
/// The first read, from the very end: normally enough, and it keeps memory low.
const TAIL: usize = 16 * 1024;

/// Finds the `oauthAccount` object without parsing or holding the whole file, which grows with
/// every project (hundreds of KiB). Read in chunks from the end, where the key usually is.
fn read_account(path: &Path) -> Option<u64> {
    let file = File::open(path).ok()?;
    let finder = Finder::new(KEY);
    let mut buf = vec![0u8; TAIL];
    let mut end = file.metadata().ok()?.len();
    loop {
        let start = end.saturating_sub(buf.len() as u64);
        let chunk = &mut buf[..usize::try_from(end - start).ok()?];
        // Fails when the file shrank meanwhile: unknown for this render.
        file.read_exact_at(chunk, start).ok()?;
        let found = finder
            .find_iter(chunk)
            .find_map(|i| parse_account(&file, start + (i + KEY.len()) as u64));
        if found.is_some() || start == 0 {
            return found;
        }
        // Overlap, so a key cut in two by the chunk boundary is still found.
        end = start + KEY.len() as u64 - 1;
        buf.resize(CHUNK, 0);
    }
}

/// Parses `: {…}` at `pos`, reading no further than the object's end.
fn parse_account(mut file: &File, pos: u64) -> Option<u64> {
    let mut colon = [0u8; 1];
    file.read_exact_at(&mut colon, pos).ok()?;
    if colon != *b":" {
        return None;
    }
    file.seek(SeekFrom::Start(pos + 1)).ok()?;
    let mut json = serde_json::Deserializer::from_reader(BufReader::with_capacity(4096, file));
    let a = OauthAccount::deserialize(&mut json).ok()?;
    if a.account.is_empty() {
        return None;
    }
    let organization = a.organization.unwrap_or_default();
    Some(fnv1a64(&format!("{}/{organization}", a.account)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(json: &str) -> Option<u64> {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(".claude.json");
        std::fs::write(&p, json).unwrap();
        read_account(&p)
    }

    #[test]
    fn account_and_organization_identify_the_login() {
        let a = read(r#"{"oauthAccount":{"accountUuid":"a","organizationUuid":"o"},"x":1}"#);
        assert!(a.is_some());
        // formatting, key order and other fields do not matter
        let pretty = "{\n  \"oauthAccount\": {\n    \"flags\": {\"n\": [1]},\n    \"organizationUuid\": \"o\",\n    \"accountUuid\": \"a\"\n  }\n}\n";
        assert_eq!(read(pretty), a);
        let other = [("b", "o"), ("a", "p")].map(|(a, o)| {
            read(&format!(
                r#"{{"oauthAccount":{{"accountUuid":"{a}","organizationUuid":"{o}"}}}}"#
            ))
        });
        assert!(other.iter().all(|o| o.is_some() && *o != a));
        assert!(read(r#"{"oauthAccount":{"accountUuid":"a","organizationUuid":null}}"#).is_some());
    }

    #[test]
    fn anything_unreadable_is_unknown() {
        assert_eq!(read_account(Path::new("/nonexistent/.claude.json")), None);
        for json in [
            "",
            "{}",
            r#"{"oauthAccount":null}"#,
            r#"{"oauthAccount":{}}"#,
            r#"{"oauthAccount":{"accountUuid":""}}"#,
            r#"{"oauthAccount":{"accountUuid":"a""#, // half written
            r#"{"list":["oauthAccount"]}"#,
            r#"{"prompt":"{\"oauthAccount\":{\"accountUuid\":\"a\"}}"}"#, // quoted text
        ] {
            assert_eq!(read(json), None, "{json}");
        }
    }

    #[test]
    fn the_key_is_found_wherever_the_chunks_split_it() {
        let account = r#""oauthAccount":{"accountUuid":"a","organizationUuid":"o"}"#;
        let want = read(&format!("{{{account}}}"));
        assert!(want.is_some());
        for after in (TAIL - 80..TAIL + 5)
            .chain(TAIL + CHUNK - 100..TAIL + CHUNK + 5)
            .chain([0, 3 * CHUNK])
        {
            let json = format!(
                r#"{{"p":"{}",{account},"q":"{}"}}"#,
                "x".repeat(CHUNK / 2),
                "y".repeat(after)
            );
            assert_eq!(read(&json), want, "{after} bytes after the account");
        }
    }
}
