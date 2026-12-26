// SPDX-License-Identifier: GPL-3.0-or-later
//! The GPU's video processor: the desktop's BGRA to the encoder's NV12, scaled.

use std::mem::ManuallyDrop;

use geserdesk_proto::Size;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
    D3D11_BIND_RENDER_TARGET, D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_RATIONAL};

use super::device::Device;
use super::Doing;
use crate::VideoError;

/// How many pictures the encoder may still be reading while the next is made.
const POOL: usize = 4;

/// RGB, full range.
const RGB_FULL: u32 = 0;
/// YCbCr with the BT.709 matrix (bit 2), 16-235 (bits 4 and 5): what a decoder
/// assumes for HD video.
const BT709_STUDIO: u32 = (1 << 2) | (1 << 4);

pub struct Converter {
    video: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    out: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
    /// The view of the one texture the capture always copies to.
    input: Option<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
}

impl Converter {
    pub fn new(device: &Device, from: Size, to: Size, fps: u32) -> Result<Self, VideoError> {
        let video: ID3D11VideoDevice = device.d3d.cast().doing("finding the video processor")?;
        let context: ID3D11VideoContext =
            device.context.cast().doing("finding the video processor")?;
        let rate = DXGI_RATIONAL {
            Numerator: fps,
            Denominator: 1,
        };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: from.w as u32,
            InputHeight: from.h as u32,
            OutputFrameRate: rate,
            OutputWidth: to.w as u32,
            OutputHeight: to.h as u32,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        // SAFETY: complete descriptions, valid out pointers, objects of one device.
        unsafe {
            let enumerator = video
                .CreateVideoProcessorEnumerator(&desc)
                .doing("making the video processor")?;
            let processor = video
                .CreateVideoProcessor(&enumerator, 0)
                .doing("making the video processor")?;
            let space = |bits| D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: bits };
            context.VideoProcessorSetStreamColorSpace(&processor, 0, &space(RGB_FULL));
            context.VideoProcessorSetOutputColorSpace(&processor, &space(BT709_STUDIO));
            // Left on, the driver "improves" the picture, which blurs text.
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);

            let mut view = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            view.Anonymous.Texture2D.MipSlice = 0;
            let out = (0..POOL)
                .map(|_| {
                    let texture = device.texture(
                        (to.w as u32, to.h as u32),
                        DXGI_FORMAT_NV12,
                        D3D11_USAGE_DEFAULT,
                        D3D11_BIND_RENDER_TARGET,
                        Default::default(),
                    )?;
                    let mut v = None;
                    video
                        .CreateVideoProcessorOutputView(&texture, &enumerator, &view, Some(&mut v))
                        .doing("making the video processor's output")?;
                    Ok((texture, v.ok_or(VideoError::NoEncoder)?))
                })
                .collect::<Result<Vec<_>, VideoError>>()?;
            Ok(Self {
                video,
                context,
                enumerator,
                processor,
                out,
                next: 0,
                input: None,
            })
        }
    }

    pub fn convert(&mut self, picture: &ID3D11Texture2D) -> Result<&ID3D11Texture2D, VideoError> {
        let input = match &self.input {
            Some((texture, view)) if texture == picture => view.clone(),
            _ => {
                let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                let mut v = None;
                // SAFETY: as in `new`.
                unsafe {
                    self.video.CreateVideoProcessorInputView(
                        picture,
                        &self.enumerator,
                        &desc,
                        Some(&mut v),
                    )
                }
                .doing("making the video processor's input")?;
                let v: ID3D11VideoProcessorInputView = v.ok_or(VideoError::NoEncoder)?;
                self.input = Some((picture.clone(), v.clone()));
                v
            }
        };
        self.next = (self.next + 1) % self.out.len();
        let (texture, view) = &self.out[self.next];
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(input)),
            ..Default::default()
        };
        // SAFETY: the stream holds a live view, released right after the call.
        let done = unsafe {
            let done = self.context.VideoProcessorBlt(
                &self.processor,
                view,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            done
        };
        done.doing("converting a picture")?;
        Ok(texture)
    }
}
