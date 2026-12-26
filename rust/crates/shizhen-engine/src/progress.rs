//! Per-transfer accounting. Resolve the selected formats again at download time:
//! a refreshed URL can select a different fallback than the preview.
use serde_json::Value;
use shizhen_model::Transfer;

#[derive(Default)]
struct Track {
    id: String,
    received: u64,
    total: u64,
    estimated: bool,
    finished: bool,
    fraction: f64,
}

impl Track {
    fn new(id: String, size: u64, estimate: u64) -> Self {
        Self {
            id,
            total: if size > 0 { size } else { estimate },
            estimated: size == 0 && estimate > 0,
            ..Self::default()
        }
    }
}

pub(super) struct ProgressState {
    clipped: bool,
    tracks: Vec<Track>,
    last: f64,
    pub(super) file_path: String,
}

fn number(s: &str) -> f64 {
    s.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or_default()
}

impl ProgressState {
    pub(super) fn new(clipped: bool) -> Self {
        Self {
            clipped,
            tracks: vec![Track::default()],
            last: 0.0,
            file_path: String::new(),
        }
    }

    fn select_tracks(&mut self, raw: &str) {
        // --download-sections may produce one remuxed stream. The input
        // tracks' full sizes are never valid totals for that operation.
        if self.clipped {
            return;
        }
        let mut fields = raw.splitn(3, '|');
        let size = number(fields.next().unwrap_or_default()) as u64;
        let estimate = number(fields.next().unwrap_or_default()) as u64;
        let formats = serde_json::from_str::<Vec<Value>>(fields.next().unwrap_or_default())
            .unwrap_or_default();
        self.tracks = formats
            .iter()
            .map(|f| {
                Track::new(
                    f["format_id"].as_str().unwrap_or_default().to_owned(),
                    f["filesize"].as_u64().unwrap_or_default(),
                    f["filesize_approx"].as_f64().unwrap_or_default() as u64,
                )
            })
            .collect();
        if self.tracks.is_empty() {
            self.tracks.push(Track::new(String::new(), size, estimate));
        }
    }

    pub(super) fn accept(&mut self, line: &str) -> Option<Transfer> {
        if let Some(rest) = line.strip_prefix("SZEND|") {
            self.file_path = serde_json::from_str(rest).ok()?;
            return None;
        }
        if let Some(rest) = line.strip_prefix("SZNUM|") {
            self.select_tracks(rest);
            return None;
        }
        if line.starts_with("SZPOST|") {
            return Some(Transfer {
                percent: 99.0,
                step: "正在整理文件".into(),
                ..Default::default()
            });
        }
        let rest = line.strip_prefix("SZ|")?;
        let p: Vec<&str> = rest.split('|').collect();
        if p.len() < 9 {
            return None;
        }
        let id = serde_json::from_str::<String>(p[6]).unwrap_or_default();
        let index = self
            .tracks
            .iter()
            .position(|t| !id.is_empty() && t.id == id)
            .or_else(|| self.tracks.iter().position(|t| !t.finished))?;
        let t = &mut self.tracks[index];
        if t.finished {
            return None;
        }
        let size = number(p[1]) as u64;
        let reported = number(p[2]) as u64;
        let finished = p[0] == "finished";
        t.received = if finished && size == 0 {
            reported.max(t.received)
        } else {
            size
        };
        t.finished = finished;
        // progress.total_bytes_estimate can extrapolate a tiny initialization
        // fragment to the entire stream. Never advertise it as a file size.
        if finished || (reported > 0 && !self.clipped) {
            t.total = if finished { t.received } else { reported };
            t.estimated = false;
        }
        if t.received > t.total || (!finished && t.estimated && t.received == t.total) {
            t.total = 0;
            t.estimated = false;
        }
        let fragments = number(p[8]);
        t.fraction = if finished {
            1.0
        } else if t.total > 0 && !t.estimated {
            t.received as f64 / t.total as f64
        } else if fragments > 0.0 {
            (number(p[7]) / fragments).min(1.0)
        } else if t.total > 0 {
            t.received as f64 / t.total as f64
        } else {
            0.0
        };

        let bytes = self
            .tracks
            .iter()
            .fold(0u64, |sum, t| sum.saturating_add(t.received));
        let total = self
            .tracks
            .iter()
            .try_fold(0u64, |sum, t| {
                if t.total == 0 {
                    None
                } else {
                    sum.checked_add(t.total)
                }
            })
            .unwrap_or(0);
        let total_estimated = total > 0 && self.tracks.iter().any(|t| t.estimated);
        let all_done = self.tracks.iter().all(|t| t.finished);
        let ratio = if total > 0 && !total_estimated {
            bytes as f64 / total as f64
        } else {
            self.tracks.iter().map(|t| t.fraction).sum::<f64>() / self.tracks.len() as f64
        };
        self.last = (ratio * 100.0).clamp(self.last, 99.0);
        let speed = if all_done { 0.0 } else { number(p[4]) };
        let eta = if speed > 0.0 && total > bytes {
            ((total - bytes) as f64 / speed).ceil().min(2_592_000.0) as u64
        } else {
            0
        };
        let step = if all_done {
            if self.tracks.len() > 1 {
                "正在合并音视频"
            } else {
                "正在整理文件"
            }
            .to_string()
        } else {
            String::new()
        };
        Some(Transfer {
            percent: self.last,
            bytes,
            total,
            total_estimated,
            speed,
            eta,
            step,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_fragment_is_not_the_file_size() {
        let mut s = ProgressState::new(false);
        s.accept("SZNUM|NA|NA|[]");
        let t = s
            .accept("SZ|downloading|1024|NA|4062|500|6|\"hls\"|0|4")
            .unwrap();
        assert_eq!((t.bytes, t.total, t.percent), (1024, 0, 0.0));
        let t = s
            .accept("SZ|downloading|1536000|NA|6144000|500|6|\"hls\"|1|4")
            .unwrap();
        assert_eq!((t.total, t.percent), (0, 25.0));
    }

    #[test]
    fn actual_tracks_replace_estimates_and_finish_once() {
        let mut s = ProgressState::new(false);
        s.accept(r#"SZNUM|NA|NA|[{"format_id":"313","filesize_approx":500},{"format_id":"140","filesize":30}]"#);
        let t = s
            .accept("SZ|downloading|100|NA|200|10|10|\"313\"|1|5")
            .unwrap();
        assert_eq!((t.total, t.total_estimated), (530, true));
        let t = s
            .accept("SZ|downloading|120|800|NA|10|10|\"313\"|2|5")
            .unwrap();
        assert_eq!((t.total, t.total_estimated, t.eta), (830, false, 71));
        s.accept("SZ|finished|800|800|NA|90|NA|\"313\"|NA|NA");
        assert!(
            s.accept("SZ|finished|800|800|NA|90|NA|\"313\"|NA|NA")
                .is_none()
        );
        let t = s
            .accept("SZ|downloading|15|40|NA|10|2|\"140\"|NA|NA")
            .unwrap();
        assert_eq!((t.bytes, t.total), (815, 840));
        let t = s
            .accept("SZ|finished|40|40|NA|90|NA|\"140\"|NA|NA")
            .unwrap();
        assert_eq!((t.bytes, t.total, t.percent), (840, 840, 99.0));
    }

    #[test]
    fn unknown_tracks_and_clips_never_show_full_source_totals() {
        let mut s = ProgressState::new(false);
        s.accept(r#"SZNUM|NA|NA|[{"format_id":"v"},{"format_id":"a"}]"#);
        let t = s
            .accept("SZ|finished|700|700|NA|90|NA|\"v\"|NA|NA")
            .unwrap();
        assert_eq!((t.bytes, t.total), (700, 0));
        let t = s.accept("SZ|downloading|1|50|NA|10|2|\"a\"|NA|NA").unwrap();
        assert_eq!((t.bytes, t.total), (701, 750));
        for clipped in [true, false] {
            let mut s = ProgressState::new(clipped);
            s.accept("SZNUM|NA|1000|[]");
            let t = s
                .accept("SZ|downloading|1500|NA|4000|10|4|\"a\"|NA|NA")
                .unwrap();
            assert_eq!(t.total, 0);
            if clipped {
                let t = s
                    .accept("SZ|downloading|1800|9000|NA|10|4|\"a\"|NA|NA")
                    .unwrap();
                assert_eq!(t.total, 0);
            }
        }
    }
}
