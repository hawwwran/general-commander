//! The pictures of the desktop's icon theme, found the way the icon theme
//! specification says: in the theme and then in the themes it inherits from, which end
//! at `hicolor`.
//!
//! Only PNG pictures are taken. A theme that has its file types as SVG alone gives
//! none, and the app then draws its own.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};

/// The pictures stand beside 14 point text at 16 pixels, and a screen may show them at
/// twice that.
const WANTED: u32 = 32;
/// Inheriting goes this deep at most; a theme that inherits from itself ends here too.
const MOST_THEMES: usize = 12;
/// A picture larger than this on a side is not one for a row of a list.
const MOST_SIDE: u32 = 512;

/// The pixels of a picture, four bytes each: red, green, blue and how solid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Default)]
pub struct IconTheme {
    /// Each theme's directories of pictures, the best size first; the themes in the
    /// order they are asked.
    themes: Vec<Vec<PathBuf>>,
}

impl IconTheme {
    /// `bases` are the directories themes are installed in, as `/usr/share/icons`.
    pub fn load(bases: &[PathBuf], name: &str) -> Self {
        let mut names = vec![name.to_owned()];
        let mut seen: HashSet<String> = HashSet::new();
        let mut themes = Vec::new();
        let mut at = 0;
        while themes.len() < MOST_THEMES {
            // Every theme ends at hicolor, whether it says so or not.
            if at == names.len() && !seen.contains("hicolor") {
                names.push("hicolor".to_owned());
            }
            let Some(name) = names.get(at).cloned() else {
                break;
            };
            at += 1;
            if !seen.insert(name.clone()) {
                continue;
            }
            let mut dirs: Vec<(u32, PathBuf)> = Vec::new();
            for base in bases {
                let root = base.join(&name);
                let Ok(index) = fs::read_to_string(root.join("index.theme")) else {
                    continue;
                };
                let index = Index::parse(&index);
                names.extend(index.inherits);
                dirs.extend(
                    index
                        .dirs
                        .into_iter()
                        .map(|(pixels, dir)| (pixels, root.join(dir))),
                );
            }
            // The size wanted first, then the larger ones, which shrink well, and the
            // smaller ones last.
            dirs.sort_by_key(|(pixels, _)| (*pixels < WANTED, pixels.abs_diff(WANTED)));
            themes.push(dirs.into_iter().map(|(_, dir)| dir).collect());
        }
        Self { themes }
    }

    /// The file of the first of `names` a theme has, the themes asked in their order:
    /// the theme's own picture of a kind of file comes before the picture of that very
    /// type in a theme it inherits from, as in GTK.
    pub fn find(&self, names: &[String]) -> Option<PathBuf> {
        self.themes.iter().find_map(|dirs| {
            names.iter().find_map(|name| {
                let file = format!("{name}.png");
                dirs.iter()
                    .map(|dir| dir.join(&file))
                    .find(|path| path.is_file())
            })
        })
    }
}

/// What an `index.theme` says that the search needs.
#[derive(Default)]
struct Index {
    inherits: Vec<String>,
    /// The directories of pictures of one size, with the pixels of a side.
    dirs: Vec<(u32, String)>,
}

impl Index {
    fn parse(text: &str) -> Self {
        let mut index = Self::default();
        let mut section = "";
        let (mut size, mut scale, mut fixed) = (0, 1, true);
        let mut close = |section: &str, size: u32, scale: u32, fixed: bool| {
            // The path of a directory comes from the file, and must stay in the theme.
            let inside = !section.split('/').any(|part| part == "..") && !section.starts_with('/');
            if section != "Icon Theme" && size > 0 && fixed && inside {
                index
                    .dirs
                    .push((size.saturating_mul(scale), section.to_owned()));
            }
        };
        for line in text.lines().map(str::trim) {
            if let Some(name) = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
            {
                close(section, size, scale, fixed);
                section = name;
                (size, scale, fixed) = (0, 1, true);
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match (section, key.trim()) {
                ("Icon Theme", "Inherits") => {
                    let named = value.split(',').map(|name| name.trim().to_owned());
                    // A name is a directory's name under the icon directories.
                    let plain = |name: &String| {
                        !name.is_empty() && !name.contains('/') && !name.starts_with('.')
                    };
                    index.inherits = named.filter(plain).collect();
                }
                (_, "Size") => size = value.trim().parse().unwrap_or(0),
                (_, "Scale") => scale = value.trim().parse().unwrap_or(1),
                // Scalable directories hold SVG, which is not read here.
                (_, "Type") => fixed = value.trim() != "Scalable",
                _ => {}
            }
        }
        close(section, size, scale, fixed);
        index
    }
}

/// Reads a PNG file into pixels. None for a file that is no PNG, is broken, or is
/// larger than a picture for a list has any reason to be.
pub fn read(path: &Path) -> Option<Picture> {
    let mut decoder = png::Decoder::new(BufReader::new(File::open(path).ok()?));
    // Palettes and grey of few bits are spread to whole bytes, and sixteen bits cut
    // to eight.
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = {
        let info = reader.info();
        (info.width, info.height)
    };
    if width == 0 || height == 0 || width > MOST_SIDE || height > MOST_SIDE {
        return None;
    }
    let mut pixels = vec![0u8; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut pixels).ok()?;
    let pixels = &pixels[..frame.buffer_size()];
    let rgba: Vec<u8> = match frame.color_type {
        png::ColorType::Rgba => pixels.to_vec(),
        png::ColorType::Rgb => {
            let pixels = pixels.as_chunks::<3>().0.iter();
            pixels
                .flat_map(|[red, green, blue]| [*red, *green, *blue, 255])
                .collect()
        }
        png::ColorType::GrayscaleAlpha => {
            let pixels = pixels.as_chunks::<2>().0.iter();
            pixels
                .flat_map(|[grey, solid]| [*grey, *grey, *grey, *solid])
                .collect()
        }
        png::ColorType::Grayscale => pixels
            .iter()
            .flat_map(|grey| [*grey, *grey, *grey, 255])
            .collect(),
        png::ColorType::Indexed => return None,
    };
    let whole = rgba.len() == width as usize * height as usize * 4;
    whole.then_some(Picture {
        width,
        height,
        rgba,
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::testdir::TestDir;

    /// Writes a PNG of one colour.
    pub fn png(path: &Path, side: u32, rgba: [u8; 4]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut encoder = png::Encoder::new(File::create(path).unwrap(), side, side);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let pixels: Vec<u8> = (0..side * side).flat_map(|_| rgba).collect();
        writer.write_image_data(&pixels).unwrap();
    }

    /// Two themes: `Bright`, with a picture for archives in two sizes, which inherits
    /// from `Plain`, with pictures for zip files and folders.
    pub fn themes(dir: &TestDir) -> PathBuf {
        let icons = dir.path().join("icons");
        let bright = icons.join("Bright");
        let plain = icons.join("Plain");
        fs::create_dir_all(&bright).unwrap();
        fs::create_dir_all(&plain).unwrap();
        fs::write(
            bright.join("index.theme"),
            "[Icon Theme]\nName=Bright\nInherits=Plain\n\
             Directories=16x16/mimetypes,16x16@2x/mimetypes,scalable/mimetypes\n\n\
             [16x16/mimetypes]\nSize=16\nContext=MimeTypes\nType=Fixed\n\n\
             [16x16@2x/mimetypes]\nSize=16\nScale=2\nContext=MimeTypes\nType=Fixed\n\n\
             [scalable/mimetypes]\nSize=16\nMinSize=8\nMaxSize=512\nType=Scalable\n",
        )
        .unwrap();
        png(
            &bright.join("16x16/mimetypes/package-x-generic.png"),
            16,
            [200, 0, 0, 255],
        );
        png(
            &bright.join("16x16@2x/mimetypes/package-x-generic.png"),
            32,
            [0, 200, 0, 255],
        );
        fs::write(
            plain.join("index.theme"),
            "[Icon Theme]\nName=Plain\nInherits=Plain,Bright,../outside\n\n\
             [48/mimes]\nSize=48\n\n[48/places]\nSize=48\n\n[../outside]\nSize=32\n",
        )
        .unwrap();
        png(
            &plain.join("48/mimes/application-zip.png"),
            48,
            [0, 0, 200, 255],
        );
        png(&plain.join("48/places/folder.png"), 48, [0, 0, 0, 128]);
        png(&icons.join("outside/secret.png"), 32, [1, 1, 1, 1]);
        icons
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_picture_is_looked_for_in_the_theme_and_then_in_those_it_inherits_from() {
        let dir = TestDir::new();
        let icons = themes(&dir);
        let theme = IconTheme::load(&[dir.path().join("nowhere"), icons.clone()], "Bright");

        // The theme's own picture of the kind, in the size for a sharp screen, before
        // the very type's picture of the theme behind it.
        let archive = theme.find(&names(&["application-zip", "package-x-generic"]));
        assert_eq!(
            archive,
            Some(icons.join("Bright/16x16@2x/mimetypes/package-x-generic.png"))
        );
        assert_eq!(
            theme.find(&names(&["inode-directory", "folder"])),
            Some(icons.join("Plain/48/places/folder.png"))
        );
        assert_eq!(theme.find(&names(&["video-x-generic"])), None);
        assert_eq!(theme.find(&names(&["secret"])), None, "outside the theme");
        assert_eq!(theme.find(&[]), None);
    }

    #[test]
    fn a_theme_that_is_not_there_gives_no_pictures() {
        let dir = TestDir::new();
        let theme = IconTheme::load(&[themes(&dir)], "Missing");
        assert_eq!(theme.find(&names(&["folder"])), None);
        assert_eq!(IconTheme::default().find(&names(&["folder"])), None);
    }

    #[test]
    fn a_png_is_read_into_its_pixels() {
        let dir = TestDir::new();
        let file = dir.path().join("dot.png");
        png(&file, 2, [10, 20, 30, 40]);
        let picture = read(&file).unwrap();
        assert_eq!((picture.width, picture.height), (2, 2));
        assert_eq!(picture.rgba, [10, 20, 30, 40].repeat(4));

        fs::write(dir.path().join("broken.png"), b"\x89PNG\r\n\x1a\nnothing").unwrap();
        assert_eq!(read(&dir.path().join("broken.png")), None);
        assert_eq!(read(&dir.path().join("missing.png")), None);
        png(&dir.path().join("huge.png"), MOST_SIDE + 1, [0, 0, 0, 0]);
        assert_eq!(read(&dir.path().join("huge.png")), None);
    }
}
