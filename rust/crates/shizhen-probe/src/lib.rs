use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use shizhen_model::{EngineError, Result, display};
use symphonia::core::codecs::{
    CODEC_TYPE_AAC, CODEC_TYPE_ALAC, CODEC_TYPE_FLAC, CODEC_TYPE_MP3, CODEC_TYPE_OPUS,
    CODEC_TYPE_VORBIS,
};
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

#[derive(Debug, Clone, Default)]
pub struct MediaProbe {
    pub width: u32,
    pub height: u32,
    pub pixels: i32,
    pub duration_seconds: f64,
    pub duration: String,
    pub has_video: bool,
    pub has_audio: bool,
    pub audio_codec: String,
    pub container: String,
}

/// Pure-Rust replacement for `ffprobe.exe` (saves ~105 MB and avoids spawning a subprocess).
/// Inspects only local files; never follows embedded network references.
pub fn probe_file(path: &Path) -> Result<MediaProbe> {
    let meta = std::fs::metadata(path).map_err(|_| EngineError::msg("无法读取媒体文件。"))?;
    if meta.len() == 0 {
        return Err(EngineError::msg("媒体文件为空。"));
    }

    let mut file = File::open(path).map_err(|_| EngineError::msg("无法打开媒体文件。"))?;
    let mut head = [0u8; 32];
    let head_len = file.read(&mut head).unwrap_or(0);
    let head = &head[..head_len];

    // Reject standalone images (same safety boundary as ffprobe's image2 check).
    if detect_image_extension(head).is_some() {
        return Err(EngineError::msg("目标文件是图片而非音视频。"));
    }

    let mut result = MediaProbe::default();

    // 1. ISO BMFF / MP4 / MOV / M4A native box inspection (accurate video width/height + duration + tracks).
    if is_isobmff(head) {
        result.container = "mp4".to_string();
        if let Ok(mp4_info) = probe_mp4(&mut file, meta.len()) {
            result.width = mp4_info.width;
            result.height = mp4_info.height;
            result.pixels = mp4_info.width.min(mp4_info.height) as i32;
            result.has_video = mp4_info.has_video;
            result.has_audio = mp4_info.has_audio;
            result.audio_codec = mp4_info.audio_codec;
            if mp4_info.duration_seconds > 0.0 {
                result.duration_seconds = mp4_info.duration_seconds;
            }
        }
    }
    // 2. Matroska / WebM EBML inspection (accurate video width/height + duration + tracks).
    else if head.len() >= 4 && head[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        result.container = "mkv".to_string();
        if let Ok(mkv_info) = probe_ebml(&mut file, meta.len()) {
            result.width = mkv_info.width;
            result.height = mkv_info.height;
            result.pixels = mkv_info.width.min(mkv_info.height) as i32;
            result.has_video = mkv_info.has_video;
            result.has_audio = mkv_info.has_audio;
            result.audio_codec = mkv_info.audio_codec;
            if mkv_info.duration_seconds > 0.0 {
                result.duration_seconds = mkv_info.duration_seconds;
            }
        }
    }

    // 3. Symphonia inspection for audio containers (MP3, FLAC, OGG, WAV, M4A, Opus) and track fallback.
    if !result.has_audio || result.duration_seconds <= 0.0 || result.audio_codec.is_empty() {
        if let Ok(sym) = probe_symphonia(path) {
            if sym.has_audio {
                result.has_audio = true;
            }
            if result.audio_codec.is_empty() && !sym.audio_codec.is_empty() {
                result.audio_codec = sym.audio_codec;
            }
            if result.duration_seconds <= 0.0 && sym.duration_seconds > 0.0 {
                result.duration_seconds = sym.duration_seconds;
            }
            if result.container.is_empty() {
                result.container = sym.container;
            }
        }
    }

    // 4. MPEG-TS fallback check.
    if !result.has_video && !result.has_audio && is_mpegts(path) {
        result.container = "mpegts".to_string();
        result.has_video = true;
        result.has_audio = true;
    }

    if !result.has_video && !result.has_audio {
        return Err(EngineError::msg("文件缺少有效的音视频轨道。"));
    }

    result.duration = display::duration(result.duration_seconds);
    Ok(result)
}

pub fn detect_image_extension(data: &[u8]) -> Option<&'static str> {
    if data.len() < 12 {
        return None;
    }
    if data[0] == 0xFF && data[1] == 0xD8 && data[2] == 0xFF {
        return Some(".jpg");
    }
    if data[0..4] == [0x89, 0x50, 0x4E, 0x47] {
        return Some(".png");
    }
    if &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Some(".webp");
    }
    if &data[0..4] == b"GIF8" {
        return Some(".gif");
    }
    if data[0] == b'B' && data[1] == b'M' {
        return Some(".bmp");
    }
    if &data[4..8] == b"ftyp" {
        let brand = &data[8..12];
        if brand == b"avif" || brand == b"avis" {
            return Some(".avif");
        }
        if brand == b"heic" || brand == b"heix" || brand == b"mif1" {
            return Some(".heic");
        }
    }
    None
}

/// Convert WebP bytes directly to high-quality JPEG in pure Rust (zero FFmpeg invocation!).
pub fn convert_webp_to_jpg(webp_bytes: &[u8]) -> Result<Vec<u8>> {
    let img = image::load_from_memory_with_format(webp_bytes, image::ImageFormat::WebP)
        .map_err(|_| EngineError::msg("WebP 图片解码失败。"))?;
    let rgb = img.to_rgb8();
    let mut out = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92);
    encoder
        .encode_image(&rgb)
        .map_err(|_| EngineError::msg("JPG 图片编码失败。"))?;
    Ok(out)
}

fn is_isobmff(head: &[u8]) -> bool {
    head.len() >= 12 && (&head[4..8] == b"ftyp" || &head[4..8] == b"moov" || &head[4..8] == b"styp")
}

fn is_mpegts(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 564];
    let Ok(n) = f.read(&mut buf) else {
        return false;
    };
    n >= 377 && buf[0] == 0x47 && buf[188] == 0x47 && buf[376] == 0x47
}

fn probe_symphonia(path: &Path) -> Result<MediaProbe> {
    let file = File::open(path).map_err(|_| EngineError::msg("无法打开音频文件。"))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|_| EngineError::msg("无法解析媒体容器。"))?;
    let format = probed.format;
    let mut info = MediaProbe::default();
    for track in format.tracks() {
        let p = &track.codec_params;
        if p.sample_rate.is_some() || p.channels.is_some() {
            info.has_audio = true;
            if info.audio_codec.is_empty() {
                info.audio_codec = match p.codec {
                    CODEC_TYPE_AAC => "aac",
                    CODEC_TYPE_MP3 => "mp3",
                    CODEC_TYPE_FLAC => "flac",
                    CODEC_TYPE_OPUS => "opus",
                    CODEC_TYPE_VORBIS => "vorbis",
                    CODEC_TYPE_ALAC => "alac",
                    _ => "audio",
                }
                .to_string();
            }
            if let (Some(n_frames), Some(tb)) = (p.n_frames, p.time_base) {
                let t = tb.calc_time(n_frames);
                let secs = t.seconds as f64 + t.frac;
                if secs > info.duration_seconds {
                    info.duration_seconds = secs;
                }
            } else if let (Some(n_frames), Some(sr)) = (p.n_frames, p.sample_rate)
                && sr > 0
            {
                let secs = n_frames as f64 / sr as f64;
                if secs > info.duration_seconds {
                    info.duration_seconds = secs;
                }
            }
        }
    }
    Ok(info)
}

/// Fast MP4/MOV/fMP4 box parser — inspects `moov` -> `mvhd` + `trak` (`tkhd`, `mdia`/`hdlr`, `stsd`).
fn probe_mp4(file: &mut File, file_len: u64) -> std::io::Result<MediaProbe> {
    file.seek(SeekFrom::Start(0))?;
    let mut info = MediaProbe::default();
    let mut pos = 0u64;
    while pos + 8 <= file_len {
        let Some((box_type, header_len, box_size)) = read_box_header(file, pos, file_len)? else {
            break;
        };
        if &box_type == b"moov" {
            let payload_len = (box_size - header_len).min(32 * 1024 * 1024) as usize;
            let mut buf = vec![0u8; payload_len];
            file.seek(SeekFrom::Start(pos + header_len))?;
            file.read_exact(&mut buf)?;
            parse_moov(&buf, &mut info);
            break;
        }
        if box_size == 0 {
            break;
        }
        pos = pos.saturating_add(box_size);
    }
    Ok(info)
}

fn read_box_header(file: &mut File, pos: u64, limit: u64) -> std::io::Result<Option<([u8; 4], u64, u64)>> {
    if pos + 8 > limit {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(pos))?;
    let mut hdr = [0u8; 8];
    file.read_exact(&mut hdr)?;
    let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
    let box_type = [hdr[4], hdr[5], hdr[6], hdr[7]];
    let (header_len, box_size) = if size32 == 1 {
        if pos + 16 > limit {
            return Ok(None);
        }
        let mut ext = [0u8; 8];
        file.read_exact(&mut ext)?;
        (16, u64::from_be_bytes(ext))
    } else if size32 == 0 {
        (8, limit - pos)
    } else {
        (8, size32)
    };
    if box_size < header_len || pos + box_size > limit {
        return Ok(None);
    }
    Ok(Some((box_type, header_len, box_size)))
}

fn iter_boxes(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let size32 = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let box_type = [data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]];
        let (hdr, size) = if size32 == 1 && pos + 16 <= data.len() {
            let s = u64::from_be_bytes(data[pos + 8..pos + 16].try_into().unwrap()) as usize;
            (16, s)
        } else if size32 == 0 {
            (8, data.len() - pos)
        } else {
            (8, size32)
        };
        if size < hdr || pos + size > data.len() {
            break;
        }
        out.push((box_type, &data[pos + hdr..pos + size]));
        pos += size;
    }
    out
}

fn parse_moov(data: &[u8], info: &mut MediaProbe) {
    for (tag, body) in iter_boxes(data) {
        if &tag == b"mvhd" && body.len() >= 20 {
            let version = body[0];
            let (scale, ticks) = if version == 1 && body.len() >= 32 {
                (
                    u32::from_be_bytes(body[20..24].try_into().unwrap()),
                    u64::from_be_bytes(body[24..32].try_into().unwrap()),
                )
            } else if version == 0 && body.len() >= 20 {
                (
                    u32::from_be_bytes(body[12..16].try_into().unwrap()),
                    u32::from_be_bytes(body[16..20].try_into().unwrap()) as u64,
                )
            } else {
                (0, 0)
            };
            if scale > 0 && ticks > 0 && ticks != u32::MAX as u64 && ticks != u64::MAX {
                let secs = ticks as f64 / scale as f64;
                if secs < 300_000_000.0 {
                    info.duration_seconds = secs;
                }
            }
        } else if &tag == b"trak" {
            parse_trak(body, info);
        }
    }
}

fn parse_trak(data: &[u8], info: &mut MediaProbe) {
    let mut tk_w = 0u32;
    let mut tk_h = 0u32;
    let mut handler = [0u8; 4];
    let mut stsd_codec = String::new();
    let mut stsd_w = 0u32;
    let mut stsd_h = 0u32;
    let mut mdhd_secs = 0.0f64;

    for (tag, body) in iter_boxes(data) {
        if &tag == b"tkhd" && body.len() >= 84 {
            let n = body.len();
            tk_w = u16::from_be_bytes([body[n - 8], body[n - 7]]) as u32;
            tk_h = u16::from_be_bytes([body[n - 4], body[n - 3]]) as u32;
        } else if &tag == b"mdia" {
            for (mtag, mbody) in iter_boxes(body) {
                if &mtag == b"hdlr" && mbody.len() >= 12 {
                    handler.copy_from_slice(&mbody[8..12]);
                } else if &mtag == b"mdhd" && mbody.len() >= 20 {
                    let version = mbody[0];
                    let (scale, ticks) = if version == 1 && mbody.len() >= 32 {
                        (
                            u32::from_be_bytes(mbody[20..24].try_into().unwrap()),
                            u64::from_be_bytes(mbody[24..32].try_into().unwrap()),
                        )
                    } else if version == 0 {
                        (
                            u32::from_be_bytes(mbody[12..16].try_into().unwrap()),
                            u32::from_be_bytes(mbody[16..20].try_into().unwrap()) as u64,
                        )
                    } else {
                        (0, 0)
                    };
                    if scale > 0 && ticks > 0 && ticks != u32::MAX as u64 && ticks != u64::MAX {
                        mdhd_secs = ticks as f64 / scale as f64;
                    }
                } else if &mtag == b"minf" {
                    for (ntag, nbody) in iter_boxes(mbody) {
                        if &ntag == b"stbl" {
                            for (stag, sbody) in iter_boxes(nbody) {
                                if &stag == b"stsd" && sbody.len() >= 16 {
                                    // FullBox (4) + entry_count (4) + first entry [size(4) + fourcc(4) + ...]
                                    let entry = &sbody[8..];
                                    if entry.len() >= 8 {
                                        let fourcc = &entry[4..8];
                                        stsd_codec = match fourcc {
                                            b"mp4a" => "aac",
                                            b"Opus" => "opus",
                                            b"fLaC" => "flac",
                                            b".mp3" => "mp3",
                                            b"alac" => "alac",
                                            _ => "",
                                        }
                                        .to_string();
                                        if entry.len() >= 36 && matches!(fourcc, b"avc1" | b"avc3" | b"hvc1" | b"hev1" | b"av01" | b"vp09" | b"mp4v") {
                                            stsd_w = u16::from_be_bytes([entry[32], entry[33]]) as u32;
                                            stsd_h = u16::from_be_bytes([entry[34], entry[35]]) as u32;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if mdhd_secs > info.duration_seconds && mdhd_secs < 300_000_000.0 {
        info.duration_seconds = mdhd_secs;
    }

    if &handler == b"vide" {
        let w = if stsd_w > 0 && stsd_w <= 16384 { stsd_w } else { tk_w };
        let h = if stsd_h > 0 && stsd_h <= 16384 { stsd_h } else { tk_h };
        if w > 0 && h > 0 && w <= 16384 && h <= 16384 {
            info.has_video = true;
            if w.min(h) > info.width.min(info.height) {
                info.width = w;
                info.height = h;
            }
        }
    } else if &handler == b"soun" {
        info.has_audio = true;
        if info.audio_codec.is_empty() && !stsd_codec.is_empty() {
            info.audio_codec = stsd_codec;
        }
    }
}

/// Lightweight EBML/Matroska/WebM header parser for video dimensions, tracks, and duration.
fn probe_ebml(file: &mut File, file_len: u64) -> std::io::Result<MediaProbe> {
    file.seek(SeekFrom::Start(0))?;
    let limit = file_len.min(512 * 1024) as usize;
    let mut buf = vec![0u8; limit];
    let n = file.read(&mut buf)?;
    buf.truncate(n);
    let mut info = MediaProbe::default();
    let mut timecode_scale = 1_000_000u64;
    let mut raw_duration = 0.0f64;
    parse_ebml_elements(&buf, &mut info, &mut timecode_scale, &mut raw_duration, 0);
    if raw_duration > 0.0 {
        info.duration_seconds = raw_duration * (timecode_scale as f64) / 1_000_000_000.0;
    }
    Ok(info)
}

fn read_vint(data: &[u8], mask_marker: bool) -> Option<(u64, usize)> {
    let first = *data.first()?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || len > data.len() {
        return None;
    }
    let mut val = if mask_marker {
        // FFmpeg commonly encodes Segment, Void and TrackEntry sizes in
        // eight bytes. Shifting a u8 by 8 panics in debug and can retain
        // the marker in release, making a short Void swallow the Tracks.
        u64::from(first) & (0xff_u64 >> len)
    } else {
        first as u64
    };
    for &b in &data[1..len] {
        val = (val << 8) | b as u64;
    }
    Some((val, len))
}

fn parse_ebml_elements(
    data: &[u8],
    info: &mut MediaProbe,
    scale: &mut u64,
    duration: &mut f64,
    depth: u8,
) {
    if depth > 6 {
        return;
    }
    let mut pos = 0usize;
    while pos < data.len() {
        let Some((id, id_len)) = read_vint(&data[pos..], false) else {
            break;
        };
        pos += id_len;
        let Some((size, sz_len)) = read_vint(&data[pos..], true) else {
            break;
        };
        pos += sz_len;
        // Unknown-size master element (Segment 0x18538067): recurse into remaining buffer.
        let end = if size == ((1u64 << (7 * sz_len)) - 1) {
            data.len()
        } else {
            pos.saturating_add(size as usize).min(data.len())
        };
        let body = &data[pos..end];
        match id {
            // Segment, Info, Tracks, TrackEntry, Video
            0x18538067 | 0x1549A966 | 0x1654AE6B | 0xAE | 0xE0 => {
                parse_ebml_elements(body, info, scale, duration, depth + 1);
            }
            // Cluster: stop scanning header!
            0x1F43B675 => break,
            // TimecodeScale
            0x2AD7B1 => {
                if let Some(v) = read_be_uint(body)
                    && v > 0
                {
                    *scale = v;
                }
            }
            // Duration (float32 or float64)
            0x4489 => {
                if body.len() == 4 {
                    *duration = f32::from_be_bytes(body.try_into().unwrap()) as f64;
                } else if body.len() == 8 {
                    *duration = f64::from_be_bytes(body.try_into().unwrap());
                }
            }
            // TrackType: 1 = video, 2 = audio
            0x83 => {
                if let Some(t) = read_be_uint(body) {
                    if t == 1 {
                        info.has_video = true;
                    } else if t == 2 {
                        info.has_audio = true;
                    }
                }
            }
            // CodecID
            0x86 => {
                if let Ok(cid) = std::str::from_utf8(body) {
                    let lower = cid.to_ascii_lowercase();
                    if lower.contains("opus") {
                        info.audio_codec = "opus".to_string();
                    } else if lower.contains("aac") {
                        info.audio_codec = "aac".to_string();
                    } else if lower.contains("vorbis") {
                        info.audio_codec = "vorbis".to_string();
                    } else if lower.contains("flac") {
                        info.audio_codec = "flac".to_string();
                    } else if lower.contains("mpeg/l3") {
                        info.audio_codec = "mp3".to_string();
                    }
                }
            }
            // PixelWidth / PixelHeight
            0xB0 => {
                if let Some(w) = read_be_uint(body)
                    && w > 0
                    && w <= 16384
                {
                    info.width = w as u32;
                }
            }
            0xBA => {
                if let Some(h) = read_be_uint(body)
                    && h > 0
                    && h <= 16384
                {
                    info.height = h as u32;
                }
            }
            _ => {}
        }
        // Even an empty element advanced past its ID and size above.
        pos = end;
    }
}

fn read_be_uint(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || bytes.len() > 8 {
        return None;
    }
    let mut v = 0u64;
    for &b in bytes {
        v = (v << 8) | b as u64;
    }
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn ebml_size_marker_is_removed_for_all_widths() {
        for len in 1..=8 {
            let mut size = vec![0; len];
            size[0] = 0x80 >> (len - 1);
            size[len - 1] |= 83;
            assert_eq!(read_vint(&size, true), Some((83, len)));
            assert_eq!(read_vint(&size[..len - 1], true), None);
        }
        assert_eq!(read_vint(&[0], true), None);
        assert_eq!(read_vint(&[1, 255, 255, 255, 255, 255, 255, 255], true),
                   Some(((1u64 << 56) - 1, 8)));
    }

    #[test]
    fn ffmpeg_padding_before_4k_video_and_opus_tracks() {
        // Unknown-length Segment, empty Void, padded Void, then two tracks.
        let mut data = b"\x18\x53\x80\x67\xff\xec\x80\xec\x01\0\0\0\0\0\0\x53".to_vec();
        data.extend([0; 83]);
        data.extend(b"\x16\x54\xae\x6b\xff");
        data.extend(b"\xae\x01\0\0\0\0\0\0\x0d\x83\x81\x01\xe0\x88\xb0\x82\x0f\x00\xba\x82\x08\x70");
        data.extend(b"\xae\x8b\x83\x81\x02\x86\x86A_OPUS");
        let mut info = MediaProbe::default();
        parse_ebml_elements(&data, &mut info, &mut 1_000_000, &mut 0.0, 0);
        assert!(info.has_video && info.has_audio);
        assert_eq!((info.width, info.height), (3840, 2160));
        assert_eq!(info.audio_codec, "opus");
    }

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("..")
            .join(".build")
            .join("fixtures")
            .join(name)
    }

    #[test]
    fn probes_real_fixtures_matching_ffprobe() {
        let slow = fixture("slow.mp4");
        if !slow.exists() {
            return;
        }
        let p = probe_file(&slow).expect("probe slow.mp4");
        assert_eq!(p.width, 1280);
        assert_eq!(p.height, 720);
        assert_eq!(p.pixels, 720);
        assert_eq!(p.duration, "00:06");
        assert!(p.has_video && p.has_audio);
        assert_eq!(p.audio_codec, "aac");

        let small = probe_file(&fixture("small.mp4")).expect("probe small.mp4");
        assert_eq!(small.pixels, 360);
        assert_eq!(small.duration, "00:06");
        assert!(small.has_video && small.has_audio);

        // Must reject images and corrupt files just like ffprobe validation!
        assert!(probe_file(&fixture("preview.jpg")).is_err());
        assert!(probe_file(&fixture("not-video.mp4")).is_err());
    }
}
