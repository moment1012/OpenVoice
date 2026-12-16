use super::*;

use windows::Win32::{
    Media::Audio::*,
    System::{Com::StructuredStorage::*, Variant::VT_BLOB},
};

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Handler(std::sync::mpsc::Sender<()>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Handler_Impl {
    fn ActivateCompleted(&self, _: Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}
pub struct Audio {
    client: IAudioClient,
    capture: IAudioCaptureClient,
}
impl Audio {
    pub unsafe fn start(pid: u32) -> Result<Self> {
        let audio = Self::prepare(pid)?;
        audio.client.Start()?;
        Ok(audio)
    }
    pub(super) unsafe fn prepare(pid: u32) -> Result<Self> {
        if pid == 0 {
            return Err(E_INVALIDARG.into());
        }
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        // BLOB borrows params on the stack. PropVariantClear must not free it.
        let mut prop = MD::new(PROPVARIANT::default());
        let inner = &mut *prop.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob = BLOB {
            cbSize: size_of_val(&params) as _,
            pBlobData: std::ptr::from_mut(&mut params).cast(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let cb: IActivateAudioInterfaceCompletionHandler = Handler(tx).into();
        let op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*prop),
            &cb,
        )?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| Error::new(E_FAIL, "声音激活超时"))?;
        let mut hr = HRESULT(0);
        let mut obj = None;
        op.GetActivateResult(&mut hr, &mut obj)?;
        hr.ok()?;
        let client: IAudioClient = obj.ok_or(Error::from(E_FAIL))?.cast()?;
        let fmt = WAVEFORMATEX {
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
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            2_000_000,
            0,
            &fmt,
            None,
        )?;
        let capture = client.GetService()?;
        Ok(Self { client, capture })
    }
    pub unsafe fn pump(
        &mut self,
        start: i64,
        mut send: impl FnMut(i64, &[u8]) -> Result<()>,
    ) -> Result<()> {
        while self.capture.GetNextPacketSize()? > 0 {
            let (mut ptr, mut n, mut flags, mut time) = (std::ptr::null_mut(), 0, 0, 0);
            self.capture
                .GetBuffer(&mut ptr, &mut n, &mut flags, None, Some(&mut time))?;
            let mut bytes = vec![0; n as usize * 4];
            if flags & 2 == 0 && !ptr.is_null() {
                std::ptr::copy_nonoverlapping(ptr, bytes.as_mut_ptr(), bytes.len())
            }
            self.capture.ReleaseBuffer(n)?;
            if flags & 4 == 0 && time as i64 >= start && n > 0 {
                send(time as i64 - start, &bytes)?;
            }
        }
        Ok(())
    }
}
impl Drop for Audio {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
use voice_client::volume::{Gain, Level};
pub static VOLUME: std::sync::LazyLock<Level> = std::sync::LazyLock::new(|| Level::new(100));
pub struct Player {
    gain: Gain,
    client: IAudioClient,
    render: IAudioRenderClient,
    capacity: u32,
}
impl Player {
    pub unsafe fn new() -> Result<Self> {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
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
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            1_600_000,
            0,
            &format,
            None,
        )?;
        let render = client.GetService()?;
        let capacity = client.GetBufferSize()?;
        client.Start()?;
        Ok(Self {
            client,
            render,
            capacity,
            gain: Gain::new(&VOLUME),
        })
    }
    pub unsafe fn push(&mut self, bytes: &[u8]) -> Result<()> {
        let n = (bytes.len() / 4) as u32;
        if n == 0
            || !bytes.len().is_multiple_of(4)
            || n + self.client.GetCurrentPadding()? > self.capacity
        {
            return Ok(());
        }
        let dest = self.render.GetBuffer(n)?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dest, bytes.len());
        self.gain.update(&VOLUME);
        self.gain
            .stereo_pcm(std::slice::from_raw_parts_mut(dest, bytes.len()));
        self.render.ReleaseBuffer(n, 0)
    }
}
