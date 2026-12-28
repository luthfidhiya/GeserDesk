// SPDX-License-Identifier: GPL-3.0-or-later
//! H.264 through GStreamer: the GPU's encoder, else x264 on the processor.

use std::time::Instant;

use geserdesk_proto::Size;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app::{AppSink, AppSrc};
use tracing::debug;

use super::convert::to_nv12;
use super::quality::Quality;
use super::Doing;
use crate::{Encoded, VideoError};

const WHAT: &str = "encoding the screen";
/// How long one picture may take before we stop waiting for it.
const PATIENCE: gst::ClockTime = gst::ClockTime::from_mseconds(500);

/// An encoder, and how it is told to answer at once: one picture in, one out, none that
/// refer to later ones, and key frames only when asked for.
struct Kind {
    name: &'static str,
    /// `{kbps}` is the bitrate, `{qp}` the quality.
    options: &'static str,
}

impl Kind {
    /// It knows no bitrate, so [`Quality`] has to hold it.
    fn constant_quality(&self) -> bool {
        self.options.contains("{qp}")
    }
}

/// What to try, best first. Many Intel GPUs with the driver Ubuntu comes with know no
/// bitrate; a constant quality on the GPU is still far less work than x264.
const KINDS: [Kind; 6] = [
    Kind {
        name: "vah264enc",
        options: "rate-control=cbr bitrate={kbps} b-frames=0 ref-frames=1 key-int-max=1024",
    },
    Kind {
        name: "vah264lpenc",
        options: "rate-control=cbr bitrate={kbps} b-frames=0 ref-frames=1 key-int-max=1024",
    },
    Kind {
        name: "vaapih264enc",
        options: "rate-control=cbr bitrate={kbps} max-bframes=0 refs=1 keyframe-period=1024",
    },
    Kind {
        name: "vah264lpenc",
        options: "rate-control=cqp qpi={qp} qpp={qp} b-frames=0 ref-frames=1 key-int-max=1024",
    },
    Kind {
        name: "vaapih264enc",
        options: "rate-control=cqp init-qp={qp} min-qp=1 max-bframes=0 refs=1 keyframe-period=1024",
    },
    Kind {
        name: "x264enc",
        options: "tune=zerolatency speed-preset=ultrafast threads=2 bitrate={kbps} bframes=0 key-int-max=2147483647 vbv-buf-capacity=300",
    },
];

/// The two sizes and the pace, which stay the same.
#[derive(Clone, Copy)]
struct Shape {
    from: Size,
    to: Size,
    fps: u32,
}

pub struct Encoder {
    line: Line,
    kind: &'static Kind,
    shape: Shape,
    quality: Option<Quality>,
}

/// A running pipeline.
struct Line {
    pipeline: gst::Pipeline,
    encoder: gst::Element,
    source: AppSrc,
    sink: AppSink,
    /// How long one picture is shown.
    each: gst::ClockTime,
    count: u64,
}

impl Encoder {
    /// The first encoder that really gives a picture: one can be there and accept its
    /// settings, and still find at the first picture that the GPU cannot do it.
    pub fn best(from: Size, to: Size, bps: u32, fps: u32) -> Result<Self, VideoError> {
        gst::init().doing(WHAT)?;
        let shape = Shape { from, to, fps };
        for kind in &KINDS {
            if gst::ElementFactory::find(kind.name).is_none() {
                continue;
            }
            match Self::open(kind, shape, bps) {
                Ok(e) => return Ok(e),
                Err(e) => debug!(encoder = kind.name, error = %e, "an encoder was passed over"),
            }
        }
        Err(VideoError::NoEncoder)
    }

    fn open(kind: &'static Kind, shape: Shape, bps: u32) -> Result<Self, VideoError> {
        let quality = kind
            .constant_quality()
            .then(|| Quality::new(bps, Instant::now()));
        let qp = quality.as_ref().map_or(0, Quality::qp);
        let mut line = Line::open(kind, shape, bps, qp)?;
        let mut black = Vec::new();
        let size = (shape.from.w as usize, shape.from.h as usize);
        to_nv12(&vec![0; size.0 * size.1 * 4], size, &mut black);
        if line.encode(black)?.is_none() {
            return Err(VideoError::NoEncoder);
        }
        // The black one is not sent; what follows has to stand alone.
        line.request_key();
        Ok(Self {
            line,
            kind,
            shape,
            quality,
        })
    }

    pub fn name(&self) -> &'static str {
        self.kind.name
    }

    /// One picture (BGRx) in, the same one out.
    pub fn encode(&mut self, picture: &[u8]) -> Result<Option<Encoded>, VideoError> {
        let from = self.shape.from;
        let mut nv12 = Vec::new();
        to_nv12(picture, (from.w as usize, from.h as usize), &mut nv12);
        let out = self.line.encode(nv12)?;
        if let (Some(q), Some(out)) = (&mut self.quality, &out) {
            if q.made(out.data.len(), out.key, Instant::now()) {
                debug!(qp = q.qp(), "another picture quality");
                // Its first picture stands alone, as a new one always does.
                self.line = Line::open(self.kind, self.shape, 0, q.qp())?;
            }
        }
        Ok(out)
    }

    pub fn request_key(&mut self) {
        self.line.request_key();
    }

    pub fn set_bitrate(&mut self, bps: u32) {
        match &mut self.quality {
            Some(q) => q.set_bitrate(bps),
            None => self.line.encoder.set_property("bitrate", kbps(bps)),
        }
    }
}

impl Line {
    fn open(kind: &Kind, shape: Shape, bps: u32, qp: u32) -> Result<Self, VideoError> {
        let Shape { from, to, fps } = shape;
        let options = kind
            .options
            .replace("{kbps}", &kbps(bps).to_string())
            .replace("{qp}", &qp.to_string());
        let line = format!(
            "appsrc name=in is-live=true format=time max-buffers=1 \
               caps=video/x-raw,format=NV12,width={},height={},framerate={fps}/1,colorimetry=bt709 \
             ! videoscale n-threads=2 add-borders=false \
             ! video/x-raw,width={},height={},pixel-aspect-ratio=1/1 \
             ! {} name=enc {options} \
             ! video/x-h264,profile=main,stream-format=byte-stream,alignment=au \
             ! appsink name=out sync=false max-buffers=4",
            from.w & !1,
            from.h & !1,
            to.w,
            to.h,
            kind.name
        );
        let pipeline = gst::parse::launch(&line)
            .doing(WHAT)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| VideoError::NoEncoder)?;
        let part = |name: &str| pipeline.by_name(name).ok_or(VideoError::NoEncoder);
        let source = part("in")?
            .downcast::<AppSrc>()
            .map_err(|_| VideoError::NoEncoder)?;
        let sink = part("out")?
            .downcast::<AppSink>()
            .map_err(|_| VideoError::NoEncoder)?;
        let encoder = part("enc")?;
        let this = Self {
            pipeline,
            encoder,
            source,
            sink,
            each: gst::ClockTime::SECOND / u64::from(fps.max(1)),
            count: 0,
        };
        this.pipeline.set_state(gst::State::Playing).doing(WHAT)?;
        Ok(this)
    }

    /// One picture (NV12) in, the same one out.
    fn encode(&mut self, picture: Vec<u8>) -> Result<Option<Encoded>, VideoError> {
        let mut buffer = gst::Buffer::from_slice(picture);
        {
            let buffer = buffer.get_mut().expect("a new buffer has one owner");
            buffer.set_pts(self.each * self.count);
            buffer.set_duration(self.each);
        }
        self.count += 1;
        if self.source.push_buffer(buffer).is_err() {
            return Err(self.trouble());
        }
        let Some(sample) = self.sink.try_pull_sample(PATIENCE) else {
            return match self.failure() {
                Some(e) => Err(e),
                None => Ok(None),
            };
        };
        let buffer = sample.buffer().ok_or(VideoError::NoEncoder)?;
        let data = buffer.map_readable().doing(WHAT)?.to_vec();
        Ok(Some(Encoded {
            key: !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT),
            data,
        }))
    }

    fn request_key(&self) {
        let event = gstreamer_video::UpstreamForceKeyUnitEvent::builder()
            .all_headers(true)
            .build();
        self.sink.send_event(event);
    }

    /// What the pipeline says went wrong, if anything.
    fn failure(&self) -> Option<VideoError> {
        let message = self
            .pipeline
            .bus()?
            .pop_filtered(&[gst::MessageType::Error])?;
        match message.view() {
            gst::MessageView::Error(e) => Some(VideoError::System {
                what: WHAT,
                detail: e.error().to_string(),
            }),
            _ => None,
        }
    }

    fn trouble(&self) -> VideoError {
        self.failure().unwrap_or(VideoError::System {
            what: WHAT,
            detail: "the encoder stopped".into(),
        })
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

fn kbps(bps: u32) -> u32 {
    (bps / 1000).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NAL unit types in an Annex B picture.
    fn units(data: &[u8]) -> Vec<u8> {
        data.windows(4)
            .filter(|w| w[..3] == [0, 0, 1])
            .map(|w| w[3] & 0x1f)
            .collect()
    }

    #[test]
    fn every_picture_comes_out_at_once_and_a_key_frame_when_asked() {
        let (from, to) = (Size::new(640, 360), Size::new(320, 180));
        gst::init().unwrap();
        // Those that this machine has; a build machine may have none.
        for kind in &KINDS {
            if gst::ElementFactory::find(kind.name).is_none() {
                continue;
            }
            match Encoder::open(kind, Shape { from, to, fps: 30 }, 2_000_000) {
                Ok(e) => gives_what_is_asked(e),
                Err(e) => eprintln!("{} does not work here: {e}", kind.name),
            }
        }
    }

    fn gives_what_is_asked(mut e: Encoder) {
        eprintln!("trying {} {}", e.name(), e.kind.options);
        let mut keys = Vec::new();
        for n in 0..12u8 {
            if n == 8 {
                e.request_key();
                e.set_bitrate(500_000);
            }
            let picture = vec![n * 20; 640 * 360 * 4];
            let out = e.encode(&picture).unwrap().expect("held back");
            if out.key {
                keys.push(n);
                let units = units(&out.data);
                assert!(units.contains(&7) && units.contains(&8), "{units:?}");
            }
        }
        assert_eq!(keys, [0, 8]);
    }
}
