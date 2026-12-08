//! Disk-backed audio plans shared by preview and export. All positions use the source clock.
use crate::{
    media,
    project::{EditMode, Project, SectionStatus},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Clip {
    pub start: f64,
    pub end: f64,
    pub wav: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    pub duration: f64,
    pub base: Option<PathBuf>,
    pub clips: Vec<Clip>,
    pub mutes: Vec<(f64, f64)>,
}

impl Plan {
    pub fn new(project: &Project, original: bool) -> Self {
        let full = !original && project.mode == EditMode::Full;
        Self {
            duration: project.duration,
            base: (!full).then(|| project.original_wav()),
            clips: if full {
                project
                    .sections
                    .iter()
                    .map(|s| Clip {
                        start: s.start,
                        end: s.end,
                        wav: match &s.status {
                            SectionStatus::Ready { wav, .. } => Some(wav.clone()),
                            _ => None,
                        },
                    })
                    .collect()
            } else {
                Vec::new()
            },
            mutes: if !original && !full && project.remove_fillers {
                project
                    .mutes
                    .iter()
                    .filter(|m| !m.restored)
                    .map(|m| (m.start, m.end))
                    .collect()
            } else {
                Vec::new()
            },
        }
    }

    pub fn ready_until(&self, from: f64) -> f64 {
        self.clips
            .iter()
            .find(|c| c.wav.is_none() && c.end > from + 0.00001)
            .map_or(self.duration, |c| c.start.max(from))
    }

    pub fn read(&self, start: f64, secs: f64) -> Result<Vec<f32>> {
        let rate = media::SAMPLE_RATE;
        let end = (start + secs).min(self.duration);
        let count =
            media::secs_to_samples(end, rate).saturating_sub(media::secs_to_samples(start, rate));
        let mut samples = if let Some(base) = &self.base {
            media::read_wav_range(base, start, end - start)?
        } else {
            Vec::new()
        };
        samples.resize(count, 0.0);
        for clip in &self.clips {
            let (a, b) = (start.max(clip.start), end.min(clip.end));
            if b <= a {
                continue;
            }
            let wav = clip
                .wav
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("this section is not ready yet"))?;
            let data = media::read_wav_range(wav, a - clip.start, b - a)?;
            let offset =
                media::secs_to_samples(a, rate).saturating_sub(media::secs_to_samples(start, rate));
            let n = data.len().min(samples.len().saturating_sub(offset));
            samples[offset..offset + n].copy_from_slice(&data[..n]);
        }
        for &(a, b) in &self.mutes {
            if b <= start || a >= end {
                continue;
            }
            let lo = media::secs_to_samples(a.max(start), rate)
                .saturating_sub(media::secs_to_samples(start, rate));
            let hi = media::secs_to_samples(b.min(end), rate)
                .saturating_sub(media::secs_to_samples(start, rate))
                .min(samples.len());
            for (i, x) in samples.iter_mut().enumerate().take(hi).skip(lo) {
                let t = start + i as f64 / rate as f64;
                // Fade into the mute from inside its boundaries; never touch neighboring words.
                let edge = (t - a).min(b - t).max(0.0);
                *x *= (1.0 - edge / 0.005).clamp(0.0, 1.0) as f32;
            }
        }
        Ok(samples)
    }

    pub fn write(&self, path: &std::path::Path) -> Result<()> {
        ensure!(
            self.clips.iter().all(|c| c.wav.is_some()),
            "regenerated audio is incomplete"
        );
        let mut writer = hound::WavWriter::create(
            path,
            hound::WavSpec {
                channels: 1,
                sample_rate: media::SAMPLE_RATE,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        let total = media::secs_to_samples(self.duration, media::SAMPLE_RATE);
        for from in (0..total).step_by(media::SAMPLE_RATE as usize) {
            for x in self.read(from as f64 / media::SAMPLE_RATE as f64, 1.0)? {
                writer.write_sample((x * 32768.0).round().clamp(-32768.0, 32767.0) as i16)?;
            }
        }
        writer.finalize()?;
        Ok(())
    }
}

pub fn waveform(project: &Project) -> Vec<f32> {
    let count = project.source_peaks.len().max(1);
    if project.mode == EditMode::Full {
        let mut out = vec![0.0; count];
        for section in &project.sections {
            let SectionStatus::Ready { peaks, .. } = &section.status else {
                continue;
            };
            if peaks.is_empty() {
                continue;
            }
            for (i, level) in out.iter_mut().enumerate() {
                let t = i as f64 * project.duration / count as f64;
                if t >= section.start && t < section.end {
                    let at = ((t - section.start) / (section.end - section.start)
                        * peaks.len() as f64) as usize;
                    *level = peaks[at.min(peaks.len() - 1)];
                }
            }
        }
        out
    } else {
        let mut out = project.source_peaks.clone();
        if project.remove_fillers {
            for (i, peak) in out.iter_mut().enumerate() {
                let (a, b) = (
                    i as f64 * project.duration / count as f64,
                    (i + 1) as f64 * project.duration / count as f64,
                );
                if project
                    .mutes
                    .iter()
                    .any(|m| !m.restored && m.start <= a && m.end >= b)
                {
                    *peak = 0.0;
                }
            }
        }
        out
    }
}

pub fn export(project: &Project) -> Result<PathBuf> {
    ensure!(
        project.exportable(),
        "finish or retry all regenerated sections before export"
    );
    std::fs::create_dir_all(project.cache_dir())?;
    let label = if project.mode == EditMode::Light {
        "initial"
    } else {
        "regenerated"
    };
    let wav = project.cache_dir().join(format!("{label}-export.wav"));
    Plan::new(project, false).write(&wav)?;
    let pending = project.dir.join(format!("{label}.pending.mp4"));
    media::mux(&project.video(), &wav, &pending)?;
    let out = project.final_video();
    std::fs::rename(pending, &out)?;
    Ok(out)
}
