use super::*;
use std::ops::Range;

#[derive(Clone)]
pub(super) struct PieceMap(Arc<[(Range<u64>, u64)]>);

impl PieceMap {
    /// Translate an original torrent range to its packed staging offset.
    pub fn position(&self, start: u64, len: u64) -> Option<u64> {
        let i = self.0.partition_point(|(range, _)| range.end <= start);
        let (range, offset) = self.0.get(i)?;
        (range.start <= start && start.checked_add(len)? <= range.end)
            .then(|| offset + (start - range.start))
    }
}

pub(super) struct Selection {
    pub files: Option<Vec<usize>>,
    pub map: PieceMap,
    pub staging_bytes: u64,
    pub output_bytes: u64,
}

impl Selection {
    pub fn new(plan: &Layout, files: Option<&[usize]>) -> Result<Self> {
        let entries = &plan.entries;
        let files = if let Some(files) = files {
            if files.is_empty()
                || files.windows(2).any(|p| p[0] >= p[1])
                || files.iter().any(|&i| entries.get(i).is_none_or(|e| e.pad))
            {
                return Err("种子文件编号无效，请重新读取清单".into());
            }
            (files.len() != entries.iter().filter(|entry| !entry.pad).count()).then_some(files)
        } else {
            None
        };
        let Some(files) = files else {
            return Ok(Self {
                files: None,
                map: PieceMap(Arc::new([(0..plan.total, 0)])),
                staging_bytes: plan.total,
                output_bytes: plan.total,
            });
        };
        let mut ranges: Vec<Range<u64>> = Vec::new();
        let mut output_bytes = 0;
        let piece = u64::from(plan.piece_len);
        for &i in files {
            let entry = &entries[i];
            if entry.len == 0 {
                continue;
            }
            output_bytes += entry.len;
            let start = entry.start / piece * piece;
            let end = (entry.start + entry.len)
                .div_ceil(piece)
                .saturating_mul(piece)
                .min(plan.total);
            if let Some(last) = ranges.last_mut()
                && start <= last.end
            {
                last.end = last.end.max(end);
            } else {
                ranges.push(start..end);
            }
        }
        if output_bytes == 0 {
            return Err("请至少选择一个有内容的文件".into());
        }
        let mut staging_bytes = 0;
        let packed = ranges
            .into_iter()
            .map(|range| {
                let offset = staging_bytes;
                staging_bytes += range.end - range.start;
                (range, offset)
            })
            .collect::<Vec<_>>();
        Ok(Self {
            files: Some(files.to_vec()),
            map: PieceMap(packed.into()),
            staging_bytes,
            output_bytes,
        })
    }

    pub fn partial(&self) -> bool {
        self.files.is_some()
    }

    pub fn includes(&self, entry: &Entry) -> bool {
        !entry.pad
            && self
                .files
                .as_ref()
                .is_none_or(|files| files.binary_search(&entry.index).is_ok())
    }

    pub fn progress(&self, state: &librqbit::TorrentStats) -> u64 {
        self.files
            .as_ref()
            .map_or(state.progress_bytes.min(self.output_bytes), |files| {
                files
                    .iter()
                    .filter_map(|&i| state.file_progress.get(i))
                    .sum::<u64>()
                    .min(self.output_bytes)
            })
    }
}
