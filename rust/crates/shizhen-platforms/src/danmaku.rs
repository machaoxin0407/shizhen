use std::fs;
use std::path::Path;

use quick_xml::Reader;
use quick_xml::events::Event;
use shizhen_model::display;

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_COMMENTS: usize = 100_000;
const PLAY_RES_X: i32 = 1920;
const PLAY_RES_Y: i32 = 1080;
const FONT_SIZE: i32 = 44;
const ROW_HEIGHT: i32 = 52;
const MAX_ROWS: usize = 16;

struct Comment {
    time: f64,
    mode: i32,
    color_rgb: u32,
    text: String,
}

pub fn convert_xml_file_to_ass(xml_path: &Path, ass_path: &Path) -> bool {
    let Ok(meta) = fs::metadata(xml_path) else {
        return false;
    };
    if meta.len() == 0 || meta.len() as usize > MAX_BYTES {
        return false;
    }
    let Ok(xml) = fs::read_to_string(xml_path) else {
        return false;
    };
    let Some(ass) = convert_xml_to_ass(&xml) else {
        return false;
    };
    let mut out = String::with_capacity(ass.len() + 3);
    out.push('\u{FEFF}');
    out.push_str(&ass);
    fs::write(ass_path, out).is_ok()
}

pub fn convert_xml_to_ass(xml: &str) -> Option<String> {
    if xml.trim().is_empty() || xml.len() > MAX_BYTES {
        return None;
    }
    // Explicitly reject DOCTYPE/ENTITY declarations (XXE guard matching C# DtdProcessing.Prohibit).
    if xml.contains("<!DOCTYPE") || xml.contains("<!ENTITY") {
        return None;
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut comments = Vec::new();
    let mut current_p: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) if e.name().as_ref() == b"d" => {
                current_p = e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"p")
                    .and_then(|a| a.unescape_value().ok())
                    .map(|v| v.into_owned());
            }
            Ok(Event::Text(t)) => {
                if let Some(attr) = current_p.take()
                    && let Ok(text) = t.unescape()
                {
                    let parts: Vec<&str> = attr.split(',').collect();
                    if parts.len() >= 4
                        && let (Ok(time), Ok(mode)) = (parts[0].parse::<f64>(), parts[1].parse::<i32>())
                        && time.is_finite()
                        && time >= 0.0
                        && matches!(mode, 1 | 2 | 3 | 4 | 5)
                    {
                        let color = parts[3].parse::<u32>().unwrap_or(0xFFFFFF) & 0xFFFFFF;
                        let clean = escape_ass(&text);
                        if !clean.is_empty() {
                            comments.push(Comment {
                                time,
                                mode,
                                color_rgb: color,
                                text: clean,
                            });
                            if comments.len() >= MAX_COMMENTS {
                                break;
                            }
                        }
                    }
                }
            }
            Ok(Event::End(e)) if e.name().as_ref() == b"d" => {
                current_p = None;
            }
            Ok(Event::Eof) => break,
            Err(_) => return None,
            _ => {}
        }
    }

    if comments.is_empty() {
        return None;
    }
    comments.sort_by(|a, b| a.time.total_cmp(&b.time));

    let mut sb = String::with_capacity(comments.len() * 96 + 512);
    sb.push_str("[Script Info]\nScriptType: v4.00+\n");
    sb.push_str(&format!("PlayResX: {PLAY_RES_X}\nPlayResY: {PLAY_RES_Y}\nScaledBorderAndShadow: yes\n\n"));
    sb.push_str("[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n");
    sb.push_str(&format!("Style: Default,Microsoft YaHei,{FONT_SIZE},&H20FFFFFF,&H20FFFFFF,&H40000000,&H60000000,1,0,0,0,100,100,0,0,1,2,1,2,20,20,20,1\n\n"));
    sb.push_str("[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n");

    let mut scroll_end = [0.0f64; MAX_ROWS];
    let mut top_end = [0.0f64; MAX_ROWS / 2];
    let mut bottom_end = [0.0f64; MAX_ROWS / 2];

    for c in comments {
        let color_tag = if c.color_rgb == 0xFFFFFF {
            String::new()
        } else {
            format!("\\c&H{}&", to_bgr(c.color_rgb))
        };
        if matches!(c.mode, 4 | 5) {
            let duration = 4.5;
            let tracks = if c.mode == 5 { &mut top_end } else { &mut bottom_end };
            let row = pick_row(tracks, c.time);
            tracks[row] = c.time + duration;
            let y = if c.mode == 5 {
                36 + row as i32 * ROW_HEIGHT
            } else {
                PLAY_RES_Y - 40 - row as i32 * ROW_HEIGHT
            };
            let align = if c.mode == 5 { 8 } else { 2 };
            sb.push_str(&format!(
                "Dialogue: 1,{},{},Default,,0,0,0,,{{\\an{align}\\pos({},{y}){color_tag}}}{}\n",
                ass_time(c.time),
                ass_time(c.time + duration),
                PLAY_RES_X / 2,
                c.text
            ));
        } else {
            let duration = 10.0;
            let tw = estimate_width(&c.text);
            let row = pick_row(&scroll_end, c.time);
            let clear = duration * (tw + 120) as f64 / (PLAY_RES_X + tw) as f64;
            scroll_end[row] = c.time + clear;
            let y = 36 + row as i32 * ROW_HEIGHT;
            let start_x = PLAY_RES_X + tw / 2;
            let end_x = -tw / 2;
            sb.push_str(&format!(
                "Dialogue: 0,{},{},Default,,0,0,0,,{{\\an8\\move({start_x},{y},{end_x},{y}){color_tag}}}{}\n",
                ass_time(c.time),
                ass_time(c.time + duration),
                c.text
            ));
        }
    }
    Some(sb)
}

fn pick_row(tracks: &[f64], time: f64) -> usize {
    let mut best = 0;
    for (i, &t) in tracks.iter().enumerate() {
        if t <= time {
            return i;
        }
        if t < tracks[best] {
            best = i;
        }
    }
    best
}

fn estimate_width(text: &str) -> i32 {
    let w: i32 = text
        .chars()
        .map(|c| if c as u32 > 127 { FONT_SIZE } else { FONT_SIZE * 3 / 5 })
        .sum();
    w.clamp(FONT_SIZE, PLAY_RES_X * 2)
}

fn to_bgr(rgb: u32) -> String {
    let r = (rgb >> 16) & 0xFF;
    let g = (rgb >> 8) & 0xFF;
    let b = rgb & 0xFF;
    format!("{b:02X}{g:02X}{r:02X}")
}

fn ass_time(seconds: f64) -> String {
    let total_cs = (seconds.max(0.0) * 100.0).floor() as u64;
    let cs = total_cs % 100;
    let total_s = total_cs / 100;
    let s = total_s % 60;
    let m = (total_s / 60) % 60;
    let h = total_s / 3600;
    format!("{h}:{m:02}:{s:02}.{cs:02}")
}

fn escape_ass(text: &str) -> String {
    let replaced = text.replace(['\r', '\n'], " ");
    display::clean(&replaced, 200)
        .replace('\\', "\\\\")
        .replace('{', "｛")
        .replace('}', "｝")
}
