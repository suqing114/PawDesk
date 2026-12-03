//! Resource packs (`*.pack`).
//!
//! * `PDPK_v1` — PawDesk's own packs (imports, pack tool without keys): not encrypted.
//!   `"PDPK_v1\0"`, u32 directory length, directory, data.
//! * `CTBP_v3` / `CTBP_v2` — CatTuber's format, AES-256-OFB encrypted. The key
//!   material is **not part of this source code**: PawDesk reads it from a local
//!   `pack_keys.bin` (in `%APPDATA%\PawDesk`, next to the exe, or at the path in
//!   `PAWDESK_PACK_KEYS`). Without it CatTuber packs cannot be opened.
//!
//! CTBP_v3 layout, little-endian:
//!   0x00  "CTBP_v3\0"
//!   0x08  u32 data length
//!   0x0c  20 bytes rolling-xor obfuscated: 16-byte digest + u32 directory length
//!   0x20  directory, AES-256-OFB (directory key)
//!   data  each entry encrypted on its own (data key), offset relative to the data start.
//! v2 stores three length-prefixed sections starting at 0x10; the third is the directory.
//!
//! Directory entries (all formats): u16 name_len, name (UTF-8, '\\' separators),
//! u64 offset, u64 size. Entries are decrypted in memory only.

use aes::cipher::{KeyIvInit, StreamCipher};
use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

type AesOfb = ofb::Ofb<aes::Aes256>;

/// Key material for CatTuber packs, loaded from `pack_keys.bin`:
/// "PDKY", 16-byte header roll key, 48-byte directory key, 48-byte data key
/// (each 48-byte set = 16-byte IV + 32-byte AES-256 key).
struct Keys {
    roll: [u8; 16],
    dir: [u8; 48],
    data: [u8; 48],
}

static KEYS: OnceLock<Option<Keys>> = OnceLock::new();

pub const KEY_FILE: &str = "pack_keys.bin";

fn key_paths() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(p) = std::env::var_os("PAWDESK_PACK_KEYS") {
        v.push(PathBuf::from(p));
    }
    v.push(crate::config::data_dir().join(KEY_FILE));
    v.push(crate::config::exe_dir().join(KEY_FILE));
    v
}

fn keys() -> Option<&'static Keys> {
    KEYS.get_or_init(|| {
        for p in key_paths() {
            let Ok(b) = std::fs::read(&p) else { continue };
            if b.len() == 116 && &b[..4] == b"PDKY" {
                let mut k = Keys { roll: [0; 16], dir: [0; 48], data: [0; 48] };
                k.roll.copy_from_slice(&b[4..20]);
                k.dir.copy_from_slice(&b[20..68]);
                k.data.copy_from_slice(&b[68..116]);
                return Some(k);
            }
        }
        None
    })
    .as_ref()
}

/// Whether CatTuber (CTBP) packs can be read and written on this machine.
pub fn ctbp_supported() -> bool {
    keys().is_some()
}

fn need_keys() -> Result<&'static Keys> {
    keys().ok_or_else(|| {
        anyhow::anyhow!(
            "this is an encrypted CatTuber pack; PawDesk needs a local {KEY_FILE} (not distributed with PawDesk) \
             in %APPDATA%\\PawDesk to read it"
        )
    })
}

fn ofb_apply(material: &[u8; 48], data: &mut [u8]) {
    let iv = &material[0..16];
    let key = &material[16..48];
    let mut c = AesOfb::new(key.into(), iv.into());
    c.apply_keystream(data);
}

fn unroll(roll: &[u8; 16], c: &[u8]) -> Vec<u8> {
    let mut prev = 0u8;
    c.iter()
        .enumerate()
        .map(|(i, &b)| {
            let o = roll[i & 15].wrapping_add(prev) ^ b;
            prev = b;
            o
        })
        .collect()
}

fn unlen(b: [u8; 4]) -> u32 {
    let n0 = b[0] ^ 0x14;
    let n1 = b[0].wrapping_sub(0x5f) ^ b[1];
    let n2 = b[1].wrapping_sub(4) ^ b[2];
    let n3 = b[3] ^ b[2].wrapping_add(0x55);
    u32::from_le_bytes([n0, n1, n2, n3])
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub offset: u64,
    pub size: u64,
}

pub struct Pack {
    pub path: PathBuf,
    raw: Vec<u8>,
    /// CTBP (CatTuber) pack: entries are AES encrypted
    encrypted: bool,
    data_start: usize,
    /// key: lower-cased, '/'-separated path
    entries: BTreeMap<String, (String, Entry)>,
}

pub fn norm(p: &str) -> String {
    let mut s = p.replace('\\', "/").to_lowercase();
    while s.contains("//") {
        s = s.replace("//", "/");
    }
    // resolve ./ and ../
    let mut parts: Vec<&str> = Vec::new();
    for seg in s.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            x => parts.push(x),
        }
    }
    parts.join("/")
}

fn parse_dir(dir: &[u8]) -> BTreeMap<String, (String, Entry)> {
    let mut m = BTreeMap::new();
    let mut p = 0usize;
    while p + 2 <= dir.len() {
        let n = u16::from_le_bytes([dir[p], dir[p + 1]]) as usize;
        p += 2;
        if p + n + 16 > dir.len() {
            break;
        }
        let name = String::from_utf8_lossy(&dir[p..p + n]).into_owned();
        p += n;
        let off = u64::from_le_bytes(dir[p..p + 8].try_into().unwrap());
        let size = u64::from_le_bytes(dir[p + 8..p + 16].try_into().unwrap());
        p += 16;
        m.insert(norm(&name), (name, Entry { offset: off, size }));
    }
    m
}

impl Pack {
    pub fn open(path: &Path) -> Result<Self> {
        let raw = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        if raw.len() < 12 {
            bail!("pack too small");
        }
        if &raw[0..8] == b"PDPK_v1\0" {
            let dir_len = u32::from_le_bytes(raw[8..12].try_into().unwrap()) as usize;
            if 12 + dir_len > raw.len() {
                bail!("directory out of range");
            }
            let entries = parse_dir(&raw[12..12 + dir_len]);
            if entries.is_empty() {
                bail!("pack directory is empty");
            }
            return Ok(Self { path: path.to_path_buf(), raw, encrypted: false, data_start: 12 + dir_len, entries });
        }
        if raw.len() < 0x20 {
            bail!("pack too small");
        }
        let is_v3 = &raw[0..8] == b"CTBP_v3\0";
        if !is_v3 && &raw[0..8] != b"CTBP_v2\0" {
            bail!("not a .pack resource (bad magic)");
        }
        let k = need_keys()?;
        let (dir_start, dir_len) = if is_v3 {
            let h = unroll(&k.roll, &raw[0x0c..0x20]);
            (0x20usize, u32::from_le_bytes(h[16..20].try_into().unwrap()) as usize)
        } else {
            let rd = |o: usize| -> Result<u32> {
                if o + 4 > raw.len() {
                    bail!("truncated v2 header");
                }
                Ok(unlen(raw[o..o + 4].try_into().unwrap()))
            };
            let mut pos = 0x10usize;
            let l1 = rd(pos)? as usize;
            pos += 4 + l1;
            let l2 = rd(pos)? as usize;
            pos += 4 + l2;
            let l3 = rd(pos)? as usize;
            pos += 4;
            (pos, l3)
        };
        if dir_start + dir_len > raw.len() {
            bail!("directory out of range");
        }
        let mut dir = raw[dir_start..dir_start + dir_len].to_vec();
        ofb_apply(&k.dir, &mut dir);
        let entries = parse_dir(&dir);
        if entries.is_empty() {
            bail!("pack directory is empty or undecodable (wrong {KEY_FILE}?)");
        }
        Ok(Self { path: path.to_path_buf(), raw, encrypted: true, data_start: dir_start + dir_len, entries })
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.values().map(|(n, _)| n.as_str())
    }

    pub fn has(&self, name: &str) -> bool {
        self.entries.contains_key(&norm(name))
    }

    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        let (_, e) = self
            .entries
            .get(&norm(name))
            .with_context(|| format!("{} not in {}", name, self.path.display()))?;
        let a = self.data_start + e.offset as usize;
        let b = a + e.size as usize;
        if b > self.raw.len() {
            bail!("entry {name} out of range");
        }
        let mut v = self.raw[a..b].to_vec();
        if self.encrypted {
            ofb_apply(&need_keys()?.data, &mut v);
        }
        Ok(v)
    }

    pub fn read_string(&self, name: &str) -> Result<String> {
        let b = self.read(name)?;
        let b = b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b);
        Ok(String::from_utf8_lossy(b).into_owned())
    }

    pub fn read_json(&self, name: &str) -> Result<serde_json::Value> {
        crate::json::parse(&self.read_string(name)?)
    }

    /// First entry whose normalized name ends with `suffix`.
    pub fn find_suffix(&self, suffix: &str) -> Option<String> {
        let s = suffix.to_lowercase();
        self.entries.keys().find(|k| k.ends_with(&s)).cloned()
    }

    pub fn find_all_suffix(&self, suffix: &str) -> Vec<String> {
        let s = suffix.to_lowercase();
        self.entries.keys().filter(|k| k.ends_with(&s)).cloned().collect()
    }

    /// Item metadata (`itemdesc`).
    pub fn info(&self) -> PackInfo {
        let j = self.read_json("itemdesc").unwrap_or_default();
        let mut titles = BTreeMap::new();
        let mut descs = BTreeMap::new();
        for it in j["ItemInfo"].as_array().into_iter().flatten() {
            let lang = it["Language"].as_str().unwrap_or("").to_string();
            titles.insert(lang.clone(), it["PackTitle"].as_str().unwrap_or("").to_string());
            descs.insert(lang, it["PackDescription"].as_str().unwrap_or("").to_string());
        }
        PackInfo {
            item_type: j["ItemType"].as_str().unwrap_or("").to_string(),
            provider: j["ProviderName"].as_str().unwrap_or("").to_string(),
            provider_id: j["ProviderID"].as_str().unwrap_or("").to_string(),
            titles,
            descs,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PackInfo {
    pub item_type: String,
    pub provider: String,
    pub provider_id: String,
    pub titles: BTreeMap<String, String>,
    pub descs: BTreeMap<String, String>,
}

impl PackInfo {
    pub fn title(&self, lang: &str) -> String {
        let want = if lang.starts_with("zh") { "schinese" } else { "english" };
        self.titles
            .get(want)
            .or_else(|| self.titles.values().next())
            .cloned()
            .unwrap_or_default()
    }
}

fn directory(entries: &[(String, Vec<u8>)]) -> (Vec<u8>, Vec<u8>) {
    let mut dir = Vec::new();
    let mut data = Vec::new();
    for (name, bytes) in entries {
        let nb = name.replace('/', "\\").into_bytes();
        dir.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        dir.extend_from_slice(&nb);
        dir.extend_from_slice(&(data.len() as u64).to_le_bytes());
        dir.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        data.extend_from_slice(bytes);
    }
    (dir, data)
}

/// PawDesk's own, unencrypted pack.
pub fn write_plain(path: &Path, entries: &[(String, Vec<u8>)]) -> Result<()> {
    let (dir, data) = directory(entries);
    let mut out = Vec::with_capacity(12 + dir.len() + data.len());
    out.extend_from_slice(b"PDPK_v1\0");
    out.extend_from_slice(&(dir.len() as u32).to_le_bytes());
    out.extend_from_slice(&dir);
    out.extend_from_slice(&data);
    std::fs::write(path, out)?;
    Ok(())
}

/// A CatTuber-compatible CTBP_v3 pack (needs the local key file).
pub fn write_v3(path: &Path, entries: &[(String, Vec<u8>)]) -> Result<()> {
    let k = need_keys()?;
    let mut dir = Vec::new();
    let mut data = Vec::new();
    for (name, bytes) in entries {
        let nb = name.replace('/', "\\").into_bytes();
        dir.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        dir.extend_from_slice(&nb);
        dir.extend_from_slice(&(data.len() as u64).to_le_bytes());
        dir.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        let mut enc = bytes.clone();
        ofb_apply(&k.data, &mut enc);
        data.extend_from_slice(&enc);
    }
    ofb_apply(&k.dir, &mut dir);
    // header: 16-byte digest (any value is accepted) + dir length, rolling-xor obfuscated
    let mut plain = [0u8; 20];
    plain[..16].copy_from_slice(&simple_digest(&data));
    plain[16..20].copy_from_slice(&(dir.len() as u32).to_le_bytes());
    let mut enc = [0u8; 20];
    let mut prev = 0u8;
    for i in 0..20 {
        let c = k.roll[i & 15].wrapping_add(prev) ^ plain[i];
        enc[i] = c;
        prev = c;
    }
    let mut out = Vec::with_capacity(0x20 + dir.len() + data.len());
    out.extend_from_slice(b"CTBP_v3\0");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&enc);
    out.extend_from_slice(&dir);
    out.extend_from_slice(&data);
    std::fs::write(path, out)?;
    Ok(())
}

/// CatTuber-compatible when the key file is present, PawDesk's plain format otherwise.
pub fn write_auto(path: &Path, entries: &[(String, Vec<u8>)]) -> Result<()> {
    if ctbp_supported() {
        write_v3(path, entries)
    } else {
        write_plain(path, entries)
    }
}

fn simple_digest(d: &[u8]) -> [u8; 16] {
    // FNV-1a 128-ish (two 64-bit lanes); only used as an opaque tag.
    let mut a: u64 = 0xcbf29ce484222325;
    let mut b: u64 = 0x84222325cbf29ce4;
    for &x in d {
        a = (a ^ x as u64).wrapping_mul(0x100000001b3);
        b = (b ^ (x as u64).rotate_left(3)).wrapping_mul(0x100000001b3);
    }
    let mut o = [0u8; 16];
    o[..8].copy_from_slice(&a.to_le_bytes());
    o[8..].copy_from_slice(&b.to_le_bytes());
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plain_roundtrip() {
        let p = std::env::temp_dir().join("pawdesk_pack_test.pack");
        write_plain(&p, &[("itemdesc".into(), b"{}".to_vec()), ("a\\b.txt".into(), b"hello".to_vec())]).unwrap();
        let k = Pack::open(&p).unwrap();
        assert_eq!(k.read("a/b.txt").unwrap(), b"hello");
    }
}
