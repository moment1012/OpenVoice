//! WASAPI shared-mode render loopbacks. Drain with the microphone event,
//! never block the voice stream waiting for a reference device.
use crate::echo::{References, Timeline};
use std::collections::{BTreeMap, BTreeSet};
use windows::core::Result;
use windows::Win32::{Media::Audio::*, System::Com::*};

struct Source {
    #[cfg(feature = "memory-diag")]
    _active: crate::memory::Active,
    id: u64,
    capture: IAudioCaptureClient,
    client: IAudioClient,
    timeline: [Timeline; 2],
}
impl Drop for Source {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
impl Source {
    unsafe fn open(endpoint: &IMMDevice, id: u64) -> Result<Self> {
        let client: IAudioClient = endpoint.Activate(CLSCTX_ALL, None)?;
        // Ask the shared engine to downmix and resample the complete system mix.
        let format = WAVEFORMATEX {
            wFormatTag: 1,
            nChannels: 2,
            nSamplesPerSec: 48000,
            nAvgBytesPerSec: 192000,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            800000,
            0,
            &format,
            None,
        )?;
        let capture = client.GetService()?;
        client.Start()?;
        Ok(Self {
            #[cfg(feature = "memory-diag")]
            _active: crate::memory::Active::new(&crate::memory::DEVICES),
            id,
            client,
            capture,
            timeline: Default::default(),
        })
    }
    unsafe fn drain(&mut self) -> Result<()> {
        while self.capture.GetNextPacketSize()? > 0 {
            let (mut data, mut count, mut flags, mut timestamp) = (std::ptr::null_mut(), 0, 0, 0);
            self.capture.GetBuffer(
                &mut data,
                &mut count,
                &mut flags,
                None,
                Some(&mut timestamp),
            )?;
            if count == 0 {
                break;
            }
            let silent = data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0 {
                // Independent mid and side references cover stereo panning
                // without training two identical paths for a mono call.
                for (channel, line) in self.timeline.iter_mut().enumerate() {
                    line.push(timestamp, count as usize, |i| {
                        if silent {
                            return 0.;
                        }
                        let pair = data.cast::<i16>().add(2 * i);
                        let left = pair.read_unaligned() as f32;
                        let right = pair.add(1).read_unaligned() as f32;
                        (if channel == 0 {
                            left + right
                        } else {
                            left - right
                        }) / 65536.
                    });
                }
            }
            self.capture.ReleaseBuffer(count)?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Loopbacks {
    sources: BTreeMap<String, Source>,
    serial: u64,
    failed: bool,
}
impl Loopbacks {
    unsafe fn refresh(&mut self, devices: &IMMDeviceEnumerator) -> Result<bool> {
        let endpoints = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let mut seen = BTreeSet::new();
        let count = endpoints.GetCount()?;
        for i in 0..count {
            let Ok(endpoint) = endpoints.Item(i) else {
                continue;
            };
            let Ok(name) = crate::audio::endpoint_id(&endpoint) else {
                continue;
            };
            seen.insert(name.clone());
            if !self.sources.contains_key(&name) {
                self.serial += 1;
                if let Ok(source) = Source::open(&endpoint, self.serial) {
                    self.sources.insert(name, source);
                }
            }
        }
        self.sources.retain(|k, _| seen.contains(k));
        Ok(count > 0 && self.sources.len() == count as usize)
    }
    pub fn update(&mut self, devices: &IMMDeviceEnumerator, enabled: bool) -> Option<String> {
        if !enabled {
            self.sources.clear();
            self.failed = false;
            return None;
        }
        {
            let ok = unsafe { self.refresh(devices) }.unwrap_or(false);
            let changed = self.failed == ok;
            self.failed = !ok;
            if changed {
                return Some(
                    if ok {
                        "系统回声参考已恢复"
                    } else if self.sources.is_empty() {
                        "无法采集系统回放，回声消除暂不可用"
                    } else {
                        "部分输出设备无法采集，回声消除范围受限"
                    }
                    .into(),
                );
            }
        }
        None
    }
    pub fn drain(&mut self) -> bool {
        let n = self.sources.len();
        self.sources.retain(|_, s| unsafe { s.drain().is_ok() });
        if self.sources.len() < n {
            self.failed = true;
            return false;
        }
        true
    }
    pub fn references(&mut self, start: u64) -> References {
        self.sources
            .values_mut()
            .flat_map(|s| {
                let id = s.id;
                s.timeline
                    .iter_mut()
                    .enumerate()
                    .map(move |(channel, line)| (2 * id + channel as u64, line.read(start)))
            })
            .collect()
    }
}
