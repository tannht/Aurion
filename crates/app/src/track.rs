//! Title, artist and cover art of an audio file, for the player.

use std::path::Path;

use base64::Engine;
use lofty::picture::PictureType;
use lofty::prelude::*;
use serde::Serialize;

/// Covers above this size are not sent to the window.
const MAX_ART_BYTES: usize = 4 << 20;

#[derive(Default, Serialize)]
pub struct TrackInfo {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// The cover as a `data:` URL: the picture in the file's tags, else a
    /// cover/folder/front image next to it.
    pub art: Option<String>,
}

pub fn read(path: &Path) -> TrackInfo {
    let mut info = TrackInfo::default();
    if let Ok(file) = lofty::read_from_path(path)
        && let Some(tag) = file.primary_tag().or_else(|| file.first_tag())
    {
        let text = |v: Option<std::borrow::Cow<'_, str>>| {
            v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
        };
        info.title = text(tag.title());
        info.artist = text(tag.artist());
        info.album = text(tag.album());
        let pictures = tag.pictures();
        if let Some(p) = pictures
            .iter()
            .find(|p| p.pic_type() == PictureType::CoverFront)
            .or(pictures.first())
        {
            let mime = p.mime_type().map_or("image/jpeg", |m| m.as_str());
            info.art = data_url(mime, p.data());
        }
    }
    if info.art.is_none() {
        info.art = folder_cover(path);
    }
    info
}

fn data_url(mime: &str, bytes: &[u8]) -> Option<String> {
    (!bytes.is_empty() && bytes.len() <= MAX_ART_BYTES).then(|| {
        format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )
    })
}

/// cover.jpg, folder.png, front.jpeg… in the file's folder.
fn folder_cover(path: &Path) -> Option<String> {
    let dir = path.parent()?;
    let mut found: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            let lower = |s: Option<&std::ffi::OsStr>| {
                s.and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase()
            };
            ["cover", "folder", "front", "album"].contains(&lower(p.file_stem()).as_str())
                && ["jpg", "jpeg", "png"].contains(&lower(p.extension()).as_str())
        })
        .collect();
    found.sort();
    let image = found.first()?;
    let mime = match image.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        _ => "image/jpeg",
    };
    data_url(mime, &std::fs::read(image).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lofty::config::WriteOptions;
    use lofty::picture::{MimeType, Picture};
    use lofty::tag::{Tag, TagType};

    /// A valid, silent 16-bit mono WAV file.
    fn wav() -> Vec<u8> {
        let data = [0u8; 400];
        let mut f = Vec::new();
        f.extend(b"RIFF");
        f.extend((36 + data.len() as u32).to_le_bytes());
        f.extend(b"WAVEfmt ");
        f.extend(16u32.to_le_bytes());
        f.extend(1u16.to_le_bytes()); // PCM
        f.extend(1u16.to_le_bytes()); // mono
        f.extend(8000u32.to_le_bytes());
        f.extend(16000u32.to_le_bytes());
        f.extend(2u16.to_le_bytes());
        f.extend(16u16.to_le_bytes());
        f.extend(b"data");
        f.extend((data.len() as u32).to_le_bytes());
        f.extend(data);
        f
    }

    #[test]
    fn reads_tags_and_cover() {
        let dir = std::env::temp_dir().join(format!("aurion-track-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tagged = dir.join("tagged.wav");
        std::fs::write(&tagged, wav()).unwrap();
        let mut tag = Tag::new(TagType::Id3v2);
        tag.set_title("Night Drive".into());
        tag.set_artist("Aurion Band".into());
        tag.push_picture(
            Picture::unchecked(vec![1, 2, 3])
                .pic_type(PictureType::CoverFront)
                .mime_type(MimeType::Png)
                .build(),
        );
        tag.save_to_path(&tagged, WriteOptions::default()).unwrap();

        let info = read(&tagged);
        assert_eq!(info.title.as_deref(), Some("Night Drive"));
        assert_eq!(info.artist.as_deref(), Some("Aurion Band"));
        assert_eq!(info.art.as_deref(), Some("data:image/png;base64,AQID"));

        // No tags: the folder's cover image instead.
        let plain = dir.join("plain.wav");
        std::fs::write(&plain, wav()).unwrap();
        std::fs::write(dir.join("Cover.JPG"), [9u8, 9, 9]).unwrap();
        let info = read(&plain);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(info.title, None);
        assert_eq!(info.art.as_deref(), Some("data:image/jpeg;base64,CQkJ"));
    }
}
