//! Runs only in the short-lived capability probe. No screen picker, frames or audio samples.
use super::*;
use crate::health::*;

pub(crate) fn media_issues() -> u32 {
    unsafe {
        if RoInitialize(RO_INIT_MULTITHREADED).is_err() {
            return UNKNOWN;
        }
        let mut flags = 0;
        if !crate::compat::PUBLISH.sound {
            flags |= OLD_SOUND
        } else if sound::Audio::prepare(std::process::id()).is_err() {
            flags |= LOOPBACK
        }
        if !crate::compat::PUBLISH.picture {
            flags |= OLD_CAPTURE
        }
        if media_api::check().is_err() || media_api::startup().is_err() {
            flags |= MEDIA;
        } else {
            if media_api::device(None).is_err() {
                flags |= GPU
            }
            // Probe the same decoder the software fallback activates, independent of D3D.
            let decoder: Result<IMFTransform> =
                CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER);
            if decoder.is_err() {
                flags |= DECODE
            }
            drop(decoder);
            if crate::compat::PUBLISH.picture && media_api::check_capture().is_err() {
                flags |= CAPTURE
            }
            if !has_encoder() {
                flags |= ENCODE
            }
            let _ = media_api::shutdown();
        }
        RoUninitialize();
        flags
    }
}

unsafe fn has_encoder() -> bool {
    let (mut ptr, mut n) = (std::ptr::null_mut(), 0);
    let ty = |sub| MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: sub,
    };
    if media_api::enumerate(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
        &ty(MFVideoFormat_NV12),
        &ty(MFVideoFormat_H264),
        &mut ptr,
        &mut n,
    )
    .is_err()
        || ptr.is_null()
    {
        return false;
    }
    let list = std::slice::from_raw_parts_mut(ptr, n as usize);
    let found = list.iter().any(Option::is_some);
    for entry in list {
        drop(entry.take());
    }
    CoTaskMemFree(Some(ptr.cast()));
    found
}
