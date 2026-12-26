// SPDX-License-Identifier: GPL-3.0-or-later
//! H.264 through Media Foundation: the GPU's encoder, else Microsoft's own.

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use geserdesk_proto::Size;
use tracing::debug;
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;

use super::device::Device;
use super::Doing;
use crate::{Encoded, VideoError};

/// How long one picture may take before we stop waiting for it.
const PATIENCE: Duration = Duration::from_millis(250);

pub struct Encoder {
    transform: IMFTransform,
    /// A GPU encoder tells when it wants and has a picture; Microsoft's just does it.
    events: Option<IMFMediaEventGenerator>,
    codec: Option<ICodecAPI>,
    /// Kept for the encoder, which only borrows it.
    _manager: Option<IMFDXGIDeviceManager>,
    /// Where a picture crosses to the CPU for the software encoder.
    staging: Option<ID3D11Texture2D>,
    name: String,
    size: Size,
    fps: u32,
    count: u64,
    /// Pictures the encoder asked for and has not been given.
    wanted: u32,
    ready: u32,
}

impl Encoder {
    /// The first encoder that accepts the work, the GPU's before the software one.
    pub fn best(device: &Device, size: Size, bps: u32, fps: u32) -> Result<Self, VideoError> {
        for activate in list(MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER) {
            match Self::open(device, &activate, size, bps, fps, true) {
                Ok(e) => return Ok(e),
                Err(e) => debug!(error = %e, "a GPU encoder was passed over"),
            }
        }
        Self::software(device, size, bps, fps)
    }

    pub fn software(device: &Device, size: Size, bps: u32, fps: u32) -> Result<Self, VideoError> {
        for activate in list(MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER) {
            match Self::open(device, &activate, size, bps, fps, false) {
                Ok(e) => return Ok(e),
                Err(e) => debug!(error = %e, "a software encoder was passed over"),
            }
        }
        Err(VideoError::NoEncoder)
    }

    fn open(
        device: &Device,
        activate: &IMFActivate,
        size: Size,
        bps: u32,
        fps: u32,
        gpu: bool,
    ) -> Result<Self, VideoError> {
        const WHAT: &str = "setting up the encoder";
        // SAFETY: Media Foundation is started; every object is live and every out
        // pointer valid.
        unsafe {
            let transform: IMFTransform = activate.ActivateObject().doing(WHAT)?;
            let mut manager = None;
            if gpu {
                let a = transform.GetAttributes().doing(WHAT)?;
                a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).doing(WHAT)?;
                let mut token = 0;
                MFCreateDXGIDeviceManager(&mut token, &mut manager).doing(WHAT)?;
                let m: &IMFDXGIDeviceManager = manager.as_ref().ok_or(VideoError::NoEncoder)?;
                m.ResetDevice(&device.d3d, token).doing(WHAT)?;
                transform
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, m.as_raw() as usize)
                    .doing(WHAT)?;
            }
            if let Ok(a) = transform.GetAttributes() {
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            // Before the types: some encoders read these only then.
            let codec = transform.cast::<ICodecAPI>().ok();
            if let Some(c) = &codec {
                set(c, &CODECAPI_AVLowLatencyMode, true.into());
                set(
                    c,
                    &CODECAPI_AVEncCommonRateControlMode,
                    (eAVEncCommonRateControlMode_CBR.0 as u32).into(),
                );
                set(c, &CODECAPI_AVEncCommonMeanBitRate, bps.into());
                set(c, &CODECAPI_AVEncMPVDefaultBPictureCount, 0u32.into());
                // Key frames only when asked for: each one is a burst on the network.
                set(c, &CODECAPI_AVEncMPVGOPSize, 100_000u32.into());
            }

            let pair = |a: u32, b: u32| (u64::from(a) << 32) | u64::from(b);
            let kind = |sub: &GUID| -> windows::core::Result<IMFMediaType> {
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                t.SetGUID(&MF_MT_SUBTYPE, sub)?;
                t.SetUINT64(&MF_MT_FRAME_SIZE, pair(size.w as u32, size.h as u32))?;
                t.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1))?;
                t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
                t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
                t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
                t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
                t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
                Ok(t)
            };
            let output = kind(&MFVideoFormat_H264).doing(WHAT)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bps).doing(WHAT)?;
            output
                .SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)
                .doing(WHAT)?;
            transform.SetOutputType(0, &output, 0).doing(WHAT)?;
            transform
                .SetInputType(0, &kind(&MFVideoFormat_NV12).doing(WHAT)?, 0)
                .doing(WHAT)?;

            let staging = if gpu {
                None
            } else {
                Some(device.texture(
                    (size.w as u32, size.h as u32),
                    DXGI_FORMAT_NV12,
                    D3D11_USAGE_STAGING,
                    Default::default(),
                    D3D11_CPU_ACCESS_READ,
                )?)
            };
            let events = gpu.then(|| transform.cast()).transpose().doing(WHAT)?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .doing(WHAT)?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .doing(WHAT)?;
            Ok(Self {
                transform,
                events,
                codec,
                _manager: manager,
                staging,
                name: name_of(activate),
                size,
                fps,
                count: 0,
                wanted: 0,
                ready: 0,
            })
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn on_gpu(&self) -> bool {
        self.events.is_some()
    }

    pub fn request_key(&mut self) {
        if let Some(c) = &self.codec {
            set(c, &CODECAPI_AVEncVideoForceKeyFrame, 1u32.into());
        }
    }

    pub fn set_bitrate(&mut self, bps: u32) {
        if let Some(c) = &self.codec {
            set(c, &CODECAPI_AVEncCommonMeanBitRate, bps.into());
        }
    }

    pub fn encode(
        &mut self,
        device: &Device,
        nv12: &ID3D11Texture2D,
    ) -> Result<Option<Encoded>, VideoError> {
        let sample = self.sample(device, nv12)?;
        let deadline = Instant::now() + PATIENCE;
        if self.on_gpu() {
            while self.wanted == 0 {
                if !self.next_event(deadline)? {
                    return Err(VideoError::System {
                        what: "encoding a picture",
                        detail: "the encoder stopped asking for pictures".into(),
                    });
                }
            }
            self.wanted -= 1;
        }
        // SAFETY: the sample is complete and the stream started.
        unsafe { self.transform.ProcessInput(0, &sample, 0) }.doing("encoding a picture")?;
        self.count += 1;
        if self.on_gpu() {
            while self.ready == 0 {
                if !self.next_event(deadline)? {
                    return Ok(None);
                }
            }
            // Normally one. More means it was holding some back; they go together, in
            // order, as one piece of the stream.
            let mut all: Option<Encoded> = None;
            while self.ready > 0 {
                self.ready -= 1;
                if let Some(e) = self.output()? {
                    match &mut all {
                        None => all = Some(e),
                        Some(a) => a.data.extend_from_slice(&e.data),
                    }
                }
            }
            return Ok(all);
        }
        self.output()
    }

    /// Take one event, waiting until `deadline`. False when none came.
    fn next_event(&mut self, deadline: Instant) -> Result<bool, VideoError> {
        let Some(events) = &self.events else {
            return Ok(false);
        };
        loop {
            // SAFETY: a live event queue.
            match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => {
                    // SAFETY: a live event.
                    let kind = unsafe { event.GetType() }.doing("reading the encoder")? as i32;
                    if kind == METransformNeedInput.0 {
                        self.wanted += 1;
                    } else if kind == METransformHaveOutput.0 {
                        self.ready += 1;
                    }
                    return Ok(true);
                }
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if Instant::now() >= deadline {
                        return Ok(false);
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) => return Err(e).doing("reading the encoder"),
            }
        }
    }

    fn sample(&self, device: &Device, nv12: &ID3D11Texture2D) -> Result<IMFSample, VideoError> {
        const WHAT: &str = "handing over a picture";
        let step = 10_000_000 / i64::from(self.fps);
        // SAFETY: the texture is NV12 of the size the encoder was set up for.
        unsafe {
            let buffer = match &self.staging {
                None => {
                    let b = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12, 0, false)
                        .doing(WHAT)?;
                    let len = b
                        .cast::<IMF2DBuffer>()
                        .and_then(|b| b.GetContiguousLength())
                        .doing(WHAT)?;
                    b.SetCurrentLength(len).doing(WHAT)?;
                    b
                }
                Some(staging) => self.to_memory(device, nv12, staging)?,
            };
            let sample = MFCreateSample().doing(WHAT)?;
            sample.AddBuffer(&buffer).doing(WHAT)?;
            sample.SetSampleTime(self.count as i64 * step).doing(WHAT)?;
            sample.SetSampleDuration(step).doing(WHAT)?;
            Ok(sample)
        }
    }

    /// Bring an NV12 picture to the CPU, its rows packed.
    fn to_memory(
        &self,
        device: &Device,
        nv12: &ID3D11Texture2D,
        staging: &ID3D11Texture2D,
    ) -> Result<IMFMediaBuffer, VideoError> {
        const WHAT: &str = "copying a picture";
        let (w, h) = (self.size.w as usize, self.size.h as usize);
        let rows = h + h / 2; // brightness, then colour at half the height
                              // SAFETY: both textures have the same size and format; the mapping holds
                              // `rows` rows of `RowPitch` bytes, and the buffer `w * rows` bytes.
        unsafe {
            let buffer = MFCreateMemoryBuffer((w * rows) as u32).doing(WHAT)?;
            device.context.CopyResource(staging, nv12);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            device
                .context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut map))
                .doing(WHAT)?;
            let mut to = std::ptr::null_mut();
            let locked = buffer.Lock(&mut to, None, None);
            if locked.is_ok() {
                for row in 0..rows {
                    std::ptr::copy_nonoverlapping(
                        map.pData.cast::<u8>().add(row * map.RowPitch as usize),
                        to.add(row * w),
                        w,
                    );
                }
                let _ = buffer.Unlock();
            }
            device.context.Unmap(staging, 0);
            locked.doing(WHAT)?;
            buffer.SetCurrentLength((w * rows) as u32).doing(WHAT)?;
            Ok(buffer)
        }
    }

    fn output(&mut self) -> Result<Option<Encoded>, VideoError> {
        const WHAT: &str = "taking an encoded picture";
        // SAFETY: the buffer entry is complete; whatever sample is in it afterwards is
        // taken out exactly once.
        unsafe {
            let info = self.transform.GetOutputStreamInfo(0).doing(WHAT)?;
            let ours = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            let sample = if info.dwFlags & ours == 0 {
                let s = MFCreateSample().doing(WHAT)?;
                let b = MFCreateMemoryBuffer(info.cbSize.max(1 << 20)).doing(WHAT)?;
                s.AddBuffer(&b).doing(WHAT)?;
                Some(s)
            } else {
                None
            };
            let mut entry = [MFT_OUTPUT_DATA_BUFFER {
                pSample: ManuallyDrop::new(sample),
                ..Default::default()
            }];
            let mut status = 0;
            let done = self.transform.ProcessOutput(0, &mut entry, &mut status);
            let sample = ManuallyDrop::take(&mut entry[0].pSample);
            ManuallyDrop::drop(&mut entry[0].pEvents);
            match done {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let t = self.transform.GetOutputAvailableType(0, 0).doing(WHAT)?;
                    self.transform.SetOutputType(0, &t, 0).doing(WHAT)?;
                    return Ok(None);
                }
                Err(e) => return Err(e).doing(WHAT),
            }
            let Some(sample) = sample else {
                return Ok(None);
            };
            let key = sample
                .GetUINT32(&MFSampleExtension_CleanPoint)
                .is_ok_and(|v| v != 0);
            let buffer = sample.ConvertToContiguousBuffer().doing(WHAT)?;
            let (mut at, mut len) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut at, None, Some(&mut len)).doing(WHAT)?;
            let data = std::slice::from_raw_parts(at, len as usize).to_vec();
            let _ = buffer.Unlock();
            Ok(Some(Encoded { key, data }))
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: a live transform; nothing uses it afterwards.
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(s) = self.transform.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}

/// Encoders differ in what they support; what one does not know it does without.
fn set(codec: &ICodecAPI, what: &GUID, value: VARIANT) {
    // SAFETY: valid pointers for the length of the call.
    if let Err(e) = unsafe { codec.SetValue(what, &value) } {
        debug!(setting = ?what, error = %e, "the encoder does not take a setting");
    }
}

fn list(flags: MFT_ENUM_FLAG) -> Vec<IMFActivate> {
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut found = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: the array returned holds `count` entries and is freed once.
    unsafe {
        if MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            None,
            Some(&output),
            &mut found,
            &mut count,
        )
        .is_err()
            || found.is_null()
        {
            return Vec::new();
        }
        let all = (0..count as usize)
            .filter_map(|i| std::ptr::read(found.add(i)))
            .collect();
        CoTaskMemFree(Some(found.cast()));
        all
    }
}

fn name_of(activate: &IMFActivate) -> String {
    let mut text = PWSTR::null();
    let mut len = 0;
    // SAFETY: on success the string is ours to free.
    unsafe {
        if activate
            .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut len)
            .is_err()
        {
            return "H.264".into();
        }
        let name = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0.cast()));
        name
    }
}

#[cfg(test)]
mod tests {
    use super::super::device::Runtime;
    use super::*;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, D3D11_USAGE_DEFAULT};
    use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};

    /// The kinds of the units in an Annex B stream.
    fn units(data: &[u8]) -> Vec<u8> {
        data.windows(4)
            .filter(|w| w[..3] == [0, 0, 1])
            .map(|w| w[3] & 0x1f)
            .collect()
    }

    fn encodes(make: fn(&Device, Size, u32, u32) -> Result<Encoder, VideoError>) {
        let _runtime = Runtime::start().unwrap();
        // SAFETY: plain values.
        let monitor = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
        let device = Device::for_monitor(monitor).unwrap();
        let size = Size::new(1366, 768);
        let mut encoder = make(&device, size, 4_000_000, 30).unwrap();
        println!("{}", encoder.name());
        let picture = device
            .texture(
                (1366, 768),
                DXGI_FORMAT_NV12,
                D3D11_USAGE_DEFAULT,
                D3D11_BIND_RENDER_TARGET,
                Default::default(),
            )
            .unwrap();
        let mut keys = Vec::new();
        for i in 0..20 {
            if i == 10 {
                encoder.request_key();
                encoder.set_bitrate(2_000_000);
            }
            let e = encoder.encode(&device, &picture).unwrap();
            let e = e.expect("a picture in, a picture out: none is held back");
            if e.key {
                let units = units(&e.data);
                assert!(units.contains(&7) && units.contains(&8), "{units:?}");
                keys.push(i);
            }
        }
        assert_eq!(keys, [0, 10], "a key frame first, and when asked for");
    }

    #[test]
    #[ignore = "needs a GPU"]
    fn the_best_encoder_gives_a_picture_for_a_picture() {
        encodes(Encoder::best);
    }

    #[test]
    #[ignore = "needs a GPU to make the pictures"]
    fn the_software_encoder_gives_a_picture_for_a_picture() {
        encodes(Encoder::software);
    }
}
