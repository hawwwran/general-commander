//! What kind of file a name, or a file's first bytes, say it is: the desktop's shared
//! MIME database (`share/mime`), the one Files reads through GIO.
//!
//! The name is asked first, as GIO does: the longest pattern that fits it wins. The
//! first bytes are looked at only where the name says nothing or names several types.
//! What is left out of GIO's way: a type that is a kind of another (the `subclasses`
//! file) plays no part in choosing between what the name and the content say.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

pub const DIRECTORY: &str = "inode/directory";
pub const UNKNOWN: &str = "application/octet-stream";
pub const TEXT: &str = "text/plain";
/// What GIO calls a file with nothing in it, whatever its name.
pub const EMPTY: &str = "application/x-zerosize";

/// How much of a file is looked at, as in GIO.
pub const HEAD: usize = 4096;

struct Pattern {
    /// As the database writes it.
    text: String,
    weight: u32,
    mime: Arc<str>,
    /// Fits only in the case it is written in.
    exact: bool,
}

/// A place in the file where some bytes are looked for.
struct Rule {
    /// How deep the rule is nested: it counts only where the rule above it, one less
    /// deep, fitted.
    depth: usize,
    offset: usize,
    /// How many places after the offset the bytes may start at.
    range: usize,
    bytes: Vec<u8>,
    mask: Option<Vec<u8>>,
}

struct Magic {
    priority: u32,
    mime: Arc<str>,
    rules: Vec<Rule>,
}

#[derive(Default)]
pub struct Types {
    /// By the whole name, in lower case.
    names: HashMap<String, Vec<Pattern>>,
    /// By what stands after the `*` a pattern begins with, in lower case.
    endings: HashMap<String, Vec<Pattern>>,
    /// Patterns with more to them than an ending.
    others: Vec<Pattern>,
    /// The most telling first.
    magic: Vec<Magic>,
    icons: HashMap<String, String>,
    generic_icons: HashMap<String, String>,
}

impl Types {
    /// Reads the databases in `dirs`, each a `mime` directory; the first has the last
    /// word on a type's picture.
    pub fn load(dirs: &[PathBuf]) -> Self {
        let mut types = Self::default();
        for dir in dirs {
            if let Ok(globs) = fs::read_to_string(dir.join("globs2")) {
                globs.lines().for_each(|line| types.add_glob(line));
            }
            if let Ok(magic) = fs::read(dir.join("magic")) {
                types.magic.extend(parse_magic(&magic));
            }
            for (file, held) in [
                ("icons", &mut types.icons),
                ("generic-icons", &mut types.generic_icons),
            ] {
                let text = fs::read_to_string(dir.join(file)).unwrap_or_default();
                for (mime, icon) in text.lines().filter_map(|line| line.split_once(':')) {
                    held.entry(mime.to_owned())
                        .or_insert_with(|| icon.to_owned());
                }
            }
        }
        types
            .magic
            .sort_by_key(|magic| std::cmp::Reverse(magic.priority));
        types
    }

    /// `50:application/zip:*.zip`, with `:cs` after it where the case counts.
    fn add_glob(&mut self, line: &str) {
        let mut fields = line.split(':');
        let (Some(weight), Some(mime), Some(text)) = (fields.next(), fields.next(), fields.next())
        else {
            return;
        };
        let Ok(weight) = weight.parse() else {
            return;
        };
        // `__NOGLOBS__` takes back the patterns of the databases after this one, which
        // nothing here leans on.
        if text.is_empty() || text == "__NOGLOBS__" {
            return;
        }
        let pattern = Pattern {
            text: text.to_owned(),
            weight,
            mime: mime.into(),
            exact: fields.any(|flag| flag == "cs"),
        };
        let special = |text: &str| text.contains(['*', '?', '[']);
        let lower = text.to_ascii_lowercase();
        match lower.strip_prefix('*') {
            _ if !special(&lower) => self.names.entry(lower).or_default().push(pattern),
            Some(ending) if !special(ending) => self
                .endings
                .entry(ending.to_owned())
                .or_default()
                .push(pattern),
            _ => self.others.push(pattern),
        }
    }

    /// The types the name stands for, the likeliest first. One: the name tells it.
    /// None or several: the content has to.
    pub fn by_name(&self, name: &str) -> Vec<Arc<str>> {
        let lower = name.to_ascii_lowercase();
        let fits = |pattern: &&Pattern, part: &str| !pattern.exact || pattern.text.ends_with(part);
        let mut found: Vec<&Pattern> = Vec::new();
        if let Some(patterns) = self.names.get(&lower) {
            found.extend(patterns.iter().filter(|pattern| fits(pattern, name)));
        }
        if found.is_empty() {
            // From the longest ending down: the first that is known wins, as `.tar.gz`
            // does over `.gz`.
            for (at, _) in lower.char_indices() {
                if let Some(patterns) = self.endings.get(&lower[at..]) {
                    found.extend(patterns.iter().filter(|pattern| fits(pattern, &name[at..])));
                }
                if !found.is_empty() {
                    break;
                }
            }
        }
        if found.is_empty() {
            let fitting = self.others.iter().filter(|pattern| {
                if pattern.exact {
                    glob(pattern.text.as_bytes(), name.as_bytes())
                } else {
                    let text = pattern.text.to_ascii_lowercase();
                    glob(text.as_bytes(), lower.as_bytes())
                }
            });
            found.extend(fitting);
            let longest = found.iter().map(|pattern| pattern.text.len()).max();
            found.retain(|pattern| Some(pattern.text.len()) == longest);
        }
        found.sort_by_key(|pattern| std::cmp::Reverse(pattern.weight));
        let mut types: Vec<Arc<str>> = Vec::new();
        for pattern in found {
            if !types.contains(&pattern.mime) {
                types.push(Arc::clone(&pattern.mime));
            }
        }
        types
    }

    /// The type the first bytes of a file give away, if any does.
    pub fn by_content(&self, head: &[u8]) -> Option<Arc<str>> {
        let told = self.magic.iter().find(|magic| any_fits(&magic.rules, head));
        told.map(|magic| Arc::clone(&magic.mime))
    }

    /// The type of a file with that name and those first bytes; `head` is empty for a
    /// file that was not looked into.
    pub fn of(&self, name: &str, head: &[u8]) -> Arc<str> {
        let named = self.by_name(name);
        if named.len() == 1 || head.is_empty() {
            return named.into_iter().next().unwrap_or_else(|| UNKNOWN.into());
        }
        match (self.by_content(head), named.first()) {
            (Some(told), _) if named.is_empty() || named.contains(&told) => told,
            (_, Some(first)) => Arc::clone(first),
            (Some(told), None) => told,
            (None, None) if is_text(head) => TEXT.into(),
            (None, None) => UNKNOWN.into(),
        }
    }

    /// The names an icon theme may have a picture of the type under, the closest
    /// first: `application-zip`, then `package-x-generic`.
    pub fn icon_names(&self, mime: &str) -> Vec<String> {
        let mut names = Vec::new();
        names.extend(self.icons.get(mime).cloned());
        names.push(mime.replace('/', "-"));
        let generic = match (self.generic_icons.get(mime), mime.split_once('/')) {
            (Some(generic), _) => Some(generic.clone()),
            (None, Some((media, _))) => Some(format!("{media}-x-generic")),
            (None, None) => None,
        };
        names.extend(generic);
        names
    }
}

/// As GIO has it: text has no control characters but the ones that space it.
fn is_text(head: &[u8]) -> bool {
    head.iter()
        .all(|byte| !byte.is_ascii_control() || byte.is_ascii_whitespace() || *byte == 8)
}

/// `*` stands for any run of bytes, `?` for one, and `[a-z1]` for one of those.
fn glob(pattern: &[u8], name: &[u8]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some((b'*', rest)) => (0..=name.len()).any(|taken| glob(rest, &name[taken..])),
        Some((b'?', rest)) => !name.is_empty() && glob(rest, &name[1..]),
        Some((b'[', rest)) => match (rest.iter().position(|byte| *byte == b']'), name.first()) {
            (Some(end), Some(byte)) => {
                in_class(&rest[..end], *byte) && glob(&rest[end + 1..], &name[1..])
            }
            _ => false,
        },
        Some((byte, rest)) => name.first() == Some(byte) && glob(rest, &name[1..]),
    }
}

fn in_class(class: &[u8], byte: u8) -> bool {
    let mut at = 0;
    while at < class.len() {
        if class.get(at + 1) == Some(&b'-') && at + 2 < class.len() {
            if (class[at]..=class[at + 2]).contains(&byte) {
                return true;
            }
            at += 3;
        } else {
            if class[at] == byte {
                return true;
            }
            at += 1;
        }
    }
    false
}

/// Whether one of the rules at the depth of the first one fits, each with one of the
/// rules nested under it, where it has any.
fn any_fits(rules: &[Rule], head: &[u8]) -> bool {
    let Some(depth) = rules.first().map(|rule| rule.depth) else {
        return false;
    };
    let mut at = 0;
    while at < rules.len() {
        let under = rules[at + 1..]
            .iter()
            .take_while(|rule| rule.depth > depth)
            .count();
        let nested = &rules[at + 1..at + 1 + under];
        if rules[at].fits(head) && (nested.is_empty() || any_fits(nested, head)) {
            return true;
        }
        at += 1 + under;
    }
    false
}

impl Rule {
    fn fits(&self, head: &[u8]) -> bool {
        let last = self.offset.saturating_add(self.range).min(head.len());
        (self.offset..last).any(|from| {
            let Some(seen) = from
                .checked_add(self.bytes.len())
                .and_then(|to| head.get(from..to))
            else {
                return false;
            };
            match &self.mask {
                None => seen == self.bytes,
                Some(mask) => (0..seen.len())
                    .all(|place| seen[place] & mask[place] == self.bytes[place] & mask[place]),
            }
        })
    }
}

/// The `magic` file: `MIME-Magic\0\n`, then for each type `[priority:type]\n` and its
/// rules, `[depth]>offset=` with two bytes of length and the bytes themselves, then
/// `&mask`, `~word size` and `+range` where the rule has them, and `\n`.
///
/// The bytes are not text, so the file is read by what each field holds and not by
/// its lines. Reading stops at the first thing that is not as described: what was read
/// until then is kept.
fn parse_magic(file: &[u8]) -> Vec<Magic> {
    let mut read = Reader(file.strip_prefix(b"MIME-Magic\0\n").unwrap_or_default());
    let mut types: Vec<Magic> = Vec::new();
    while let Some(first) = read.peek() {
        if first == b'[' {
            let Some(header) = read.line() else { break };
            let header = String::from_utf8_lossy(&header[1..]);
            let parsed = header.strip_suffix(']').and_then(|inner| {
                let (priority, mime) = inner.split_once(':')?;
                Some((priority.parse().ok()?, mime.into()))
            });
            let Some((priority, mime)) = parsed else {
                break;
            };
            types.push(Magic {
                priority,
                mime,
                rules: Vec::new(),
            });
        } else {
            let (Some(rule), Some(magic)) = (read.rule(), types.last_mut()) else {
                break;
            };
            magic.rules.push(rule);
        }
    }
    types
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn peek(&self) -> Option<u8> {
        self.0.first().copied()
    }

    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn skip(&mut self, byte: u8) -> bool {
        let there = self.peek() == Some(byte);
        if there {
            self.0 = &self.0[1..];
        }
        there
    }

    /// To the end of the line, which is taken off too.
    fn line(&mut self) -> Option<&'a [u8]> {
        let end = self.0.iter().position(|byte| *byte == b'\n')?;
        let line = self.take(end);
        self.skip(b'\n');
        line
    }

    /// The digits here; none of them is nought.
    fn number(&mut self) -> Option<usize> {
        let digits = self
            .0
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let text = std::str::from_utf8(self.take(digits)?).ok()?;
        if text.is_empty() {
            Some(0)
        } else {
            text.parse().ok()
        }
    }

    fn rule(&mut self) -> Option<Rule> {
        let depth = self.number()?;
        if !self.skip(b'>') {
            return None;
        }
        let offset = self.number()?;
        if !self.skip(b'=') {
            return None;
        }
        let length = self.take(2)?;
        let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
        let mut bytes = self.take(length)?.to_vec();
        let mut mask = match self.skip(b'&') {
            true => Some(self.take(length)?.to_vec()),
            false => None,
        };
        let word = match self.skip(b'~') {
            true => self.number()?,
            false => 1,
        };
        let range = match self.skip(b'+') {
            true => self.number()?,
            false => 1,
        };
        if !self.skip(b'\n') || length == 0 {
            return None;
        }
        // Numbers of more than a byte are written the big end first, and stand in the
        // file the way this machine writes them.
        if cfg!(target_endian = "little") && word > 1 {
            for part in [Some(&mut bytes), mask.as_mut()].into_iter().flatten() {
                part.chunks_exact_mut(word).for_each(<[u8]>::reverse);
            }
        }
        Some(Rule {
            depth,
            offset,
            range: range.max(1),
            bytes,
            mask,
        })
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::testdir::TestDir;

    /// A small database: some patterns, pictures, and what a few kinds of file start
    /// with.
    pub fn database(dir: &TestDir) -> PathBuf {
        let mime = dir.path().join("mime");
        fs::create_dir_all(&mime).unwrap();
        let globs = "# comment\n\
            50:application/zip:*.zip\n\
            50:application/gzip:*.gz\n\
            50:application/x-compressed-tar:*.tar.gz\n\
            50:text/plain:*.txt\n\
            50:text/x-csrc:*.c\n\
            50:text/x-c++src:*.C:cs\n\
            50:text/x-makefile:makefile\n\
            50:text/x-readme:readme*\n\
            50:application/x-troff-man:*.[1-9]\n\
            60:text/x-matlab:*.m\n\
            50:text/x-objcsrc:*.m\n\
            50:image/png:*.png\n";
        fs::write(mime.join("globs2"), globs).unwrap();
        fs::write(
            mime.join("generic-icons"),
            "application/zip:package-x-generic\ninode/directory:folder\n",
        )
        .unwrap();
        let mut magic = b"MIME-Magic\0\n".to_vec();
        // A zip starts with PK and two bytes that tell what follows.
        magic.extend(b"[60:application/zip]\n>0=\0\x04PK\x03\x04\n");
        // A script: `#!` and, soon after it, the name of the shell.
        magic.extend(b"[50:application/x-shellscript]\n>0=\0\x02#!\n1>2=\0\x07/bin/sh+16\n");
        // Objective-C, weaker than the pattern for MATLAB, told by its first word.
        magic.extend(b"[40:text/x-objcsrc]\n>0=\0\x07#import\n");
        // A masked rule: the top bit of the second byte must be set.
        magic.extend(b"[30:application/x-masked]\n>0=\0\x02M\x80&\xff\x80\n");
        // Two bytes that are one number, the big end first.
        magic.extend(b"[20:application/x-word]\n>0=\0\x02\x12\x34~2\n");
        fs::write(mime.join("magic"), magic).unwrap();
        mime
    }

    fn types() -> Types {
        let dir = TestDir::new();
        Types::load(&[database(&dir)])
    }

    fn named(types: &Types, name: &str) -> Vec<String> {
        let found = types.by_name(name);
        found.iter().map(|mime| mime.to_string()).collect()
    }

    #[test]
    fn the_longest_pattern_that_fits_a_name_tells_its_type() {
        let types = types();
        assert_eq!(named(&types, "photos.ZIP"), ["application/zip"]);
        assert_eq!(
            named(&types, "site.tar.gz"),
            ["application/x-compressed-tar"]
        );
        assert_eq!(named(&types, "log.gz"), ["application/gzip"]);
        assert_eq!(named(&types, "Makefile"), ["text/x-makefile"]);
        assert_eq!(named(&types, "README.md"), ["text/x-readme"]);
        assert_eq!(named(&types, "ls.1"), ["application/x-troff-man"]);
        assert!(named(&types, "ls.0").is_empty());
        assert!(named(&types, "notes").is_empty());
        assert!(named(&types, "").is_empty());
        // A pattern that is the whole of the name.
        assert_eq!(named(&types, ".txt"), ["text/plain"]);
    }

    #[test]
    fn a_pattern_marked_so_fits_only_in_its_own_case() {
        let types = types();
        assert_eq!(named(&types, "main.c"), ["text/x-csrc"]);
        assert_eq!(named(&types, "main.C"), ["text/x-csrc", "text/x-c++src"]);
    }

    #[test]
    fn a_name_of_several_types_lists_the_likeliest_first() {
        assert_eq!(
            named(&types(), "plot.m"),
            ["text/x-matlab", "text/x-objcsrc"]
        );
    }

    #[test]
    fn the_first_bytes_tell_what_the_name_does_not() {
        let types = types();
        assert_eq!(&*types.of("archive", b"PK\x03\x04rest"), "application/zip");
        assert_eq!(&*types.of("notes", b"Dear all,\n"), TEXT);
        assert_eq!(&*types.of("blob", b"\x00\x01\x02"), UNKNOWN);
        assert_eq!(&*types.of("blob", b""), UNKNOWN);
        // The name is enough, whatever is inside.
        assert_eq!(&*types.of("notes.txt", b"PK\x03\x04"), "text/plain");
        // Between the types of a name the content chooses, and the likeliest stays
        // where it does not.
        assert_eq!(&*types.of("view.m", b"#import <Cocoa.h>"), "text/x-objcsrc");
        assert_eq!(&*types.of("plot.m", b"x = 1;"), "text/x-matlab");
        assert_eq!(&*types.of("plot.m", b"PK\x03\x04"), "text/x-matlab");
    }

    #[test]
    fn a_nested_rule_counts_only_under_the_one_above_it() {
        let types = types();
        let told = |head: &[u8]| types.by_content(head).map(|mime| mime.to_string());
        assert_eq!(
            told(b"#!/bin/sh\necho").as_deref(),
            Some("application/x-shellscript")
        );
        assert_eq!(
            told(b"#! /usr/bin/sh\n").as_deref(),
            Some("application/x-shellscript"),
            "the shell may start some places later"
        );
        assert_eq!(told(b"#!/usr/bin/python3\n"), None);
        assert_eq!(told(b"x /bin/sh"), None);
        assert_eq!(told(b"#"), None, "shorter than what is looked for");
    }

    #[test]
    fn a_rule_can_look_at_some_bits_only_and_at_numbers() {
        let types = types();
        let told = |head: &[u8]| types.by_content(head).map(|mime| mime.to_string());
        assert_eq!(told(b"M\x81").as_deref(), Some("application/x-masked"));
        assert_eq!(told(b"M\xff").as_deref(), Some("application/x-masked"));
        assert_eq!(told(b"M\x7f"), None);
        let number = 0x1234u16.to_ne_bytes();
        assert_eq!(told(&number).as_deref(), Some("application/x-word"));
    }

    #[test]
    fn a_magic_file_that_breaks_off_keeps_what_was_read() {
        let mut magic = b"MIME-Magic\0\n[60:application/zip]\n>0=\0\x04PK\x03\x04\n".to_vec();
        magic.extend(b"[50:text/x-half]\n>0=\0\x09ab");
        let read = parse_magic(&magic);
        assert_eq!(read.len(), 2);
        assert_eq!((read[0].rules.len(), read[1].rules.len()), (1, 0));
        assert!(parse_magic(b"not a magic file").is_empty());
        assert!(parse_magic(b"").is_empty());
    }

    #[test]
    fn a_type_has_its_own_picture_and_one_for_its_kind() {
        let types = types();
        assert_eq!(
            types.icon_names("application/zip"),
            ["application-zip", "package-x-generic"]
        );
        assert_eq!(
            types.icon_names("image/png"),
            ["image-png", "image-x-generic"]
        );
        assert_eq!(types.icon_names(DIRECTORY), ["inode-directory", "folder"]);
    }

    #[test]
    fn text_is_told_from_other_bytes() {
        assert!(is_text("Příliš žluťoučký kůň\r\n\tpěl".as_bytes()));
        assert!(!is_text(b"\x7fELF\x02\x01\x01\0"));
    }

    #[test]
    #[ignore = "reads the MIME database of this machine"]
    fn the_database_of_this_machine_is_read() {
        let types = Types::load(&[PathBuf::from("/usr/share/mime")]);
        assert_eq!(named(&types, "a.zip"), ["application/zip"]);
        assert!(types.magic.len() > 300, "{} types", types.magic.len());
        assert_eq!(&*types.of("x", b"PK\x03\x04"), "application/zip");
    }
}
