//! In-process video decoders (software CPU and optional Linux VA-API with CPU fallback).
mod vaapi;
pub use vaapi::{DecodeEvidence, VaFailure, VaOpenFailure, VaOpenStage, VaTimings, VideoDecoder};

use crate::{
    EncodedPacket, MAX_PACKET_PAYLOAD_BYTES, MediaCodec, MediaError, VideoDimensions, VideoStream,
};
use bytes::Buf;
use corvette_domain::CameraId;
use rust_h264::{
    decoder::Decoder as Avc,
    nal::{self, NalUnitType},
};
use rust_h265::{Decoder as Hevc, PixelData};
use std::sync::Arc;

/// Owned tightly packed, 8-bit visible luma. Generation identity is local to a decoder session.
#[derive(Debug)]
pub struct Luma {
    pub camera_id: CameraId,
    pub generation: Arc<()>,
    pub start_unix_us: i64,
    pub pts_us: i64,
    pub stride: usize,
    pub height: usize,
    pub y: Vec<u8>,
}

/// The decoder's original owned planes. Only 8-bit 4:2:0 supplies U and V.
/// Other supported luma formats remain usable for motion and replay.
pub struct Picture {
    pub luma: Luma,
    pub chroma: Option<[Vec<u8>; 2]>,
    pub is_keyframe: bool,
}
pub(super) struct Planes {
    pub(super) dimensions: VideoDimensions,
    pub(super) y: Vec<u8>,
    pub(super) chroma: Option<[Vec<u8>; 2]>,
}

#[derive(Default)]
pub struct CpuDecoder(Option<Session>);
struct Session {
    video: Arc<VideoStream>,
    generation: Arc<()>,
    backend: Backend,
}
enum Backend {
    Avc(Box<Avc>),
    Hevc(Box<Hevc>),
}

fn invalid() -> MediaError {
    MediaError::MalformedStream("invalid or unsupported CPU video frame".into())
}

impl CpuDecoder {
    /// Never retain references from failed or incomplete pictures. A new parameter
    /// object is also the discontinuity marker on an RTP gap or format change.
    pub fn push(&mut self, packet: &EncodedPacket) -> Result<Option<Luma>, MediaError> {
        Ok(self.push_picture(packet)?.map(|p| p.luma))
    }

    /// Like `push`, but transfer the chroma planes to a colour consumer too.
    pub fn push_picture(&mut self, packet: &EncodedPacket) -> Result<Option<Picture>, MediaError> {
        let previous = self.0.take();
        let video = packet.video.as_ref().ok_or_else(invalid)?;
        let mut session = match previous.filter(|s| Arc::ptr_eq(&s.video, video)) {
            Some(s) => s,
            None if packet.is_keyframe => Session {
                video: video.clone(),
                generation: Arc::new(()),
                backend: Backend::open(video).ok_or_else(invalid)?,
            },
            None => return Ok(None),
        };
        let Planes {
            dimensions,
            y,
            chroma,
        } = session
            .backend
            .picture(&packet.payload)
            .ok_or_else(invalid)?;
        let stride = dimensions.width as usize;
        let height = dimensions.height as usize;
        if Some(dimensions) != video.descriptor.dimensions
            || stride.checked_mul(height) != Some(y.len())
        {
            return Err(invalid());
        }
        let frame = Luma {
            camera_id: packet.camera_id.clone(),
            generation: session.generation.clone(),
            start_unix_us: video.start_unix_us,
            pts_us: packet.pts_us,
            stride,
            height,
            y,
        };
        self.0 = Some(session);
        Ok(Some(Picture {
            luma: frame,
            chroma,
            is_keyframe: packet.is_keyframe,
        }))
    }
}

pub(super) fn validate_stream_bounds(video: &VideoStream) -> Option<(VideoDimensions, &[u8])> {
    let desc = &video.descriptor;
    let dims @ VideoDimensions {
        width: 1..=4096,
        height: 1..=2304,
    } = desc.dimensions?
    else {
        return None;
    };
    let data = &desc.extradata;
    if !matches!(data.len(), 1..=262_144) {
        return None;
    }
    Some((dims, data))
}

impl Backend {
    fn open(video: &VideoStream) -> Option<Self> {
        let (_, data) = validate_stream_bounds(video)?;
        match video.descriptor.codec {
            MediaCodec::H264 => avc(data).map(Self::Avc),
            MediaCodec::H265 => hevc(data).map(Self::Hevc),
            _ => None,
        }
    }

    fn picture(&mut self, payload: &[u8]) -> Option<Planes> {
        validate_units(payload)?;
        let (w, h, y, chroma) = match self {
            Self::Avc(d) => {
                for unit in nal::parse_avcc(payload, 4) {
                    if matches!(
                        unit.nal_unit_type,
                        NalUnitType::Slice | NalUnitType::SliceIdr
                    ) {
                        d.decode_nal(&unit).ok()?.is_none().then_some(())?;
                    }
                }
                let f = d.flush()?;
                let chroma = matches!(f.chroma_format, rust_h264::decoder::ChromaFormat::Yuv420)
                    .then_some([f.u, f.v]);
                (f.width, f.height, f.y, chroma)
            }
            Self::Hevc(d) => {
                for unit in rust_h265::parse_hvcc(payload, 4) {
                    if unit.nal_unit_type.is_vcl() {
                        d.decode_nal(&unit).ok()?.is_none().then_some(())?;
                    }
                }
                let f = d.flush()?;
                let PixelData::U8(y) = f.y else { return None };
                let chroma = match (f.chroma_format_idc, f.u, f.v) {
                    (1, PixelData::U8(u), PixelData::U8(v)) => Some([u, v]),
                    _ => None,
                };
                (f.width, f.height, y, chroma)
            }
        };
        Some(Planes {
            dimensions: VideoDimensions::new(w, h).ok()?,
            y,
            chroma,
        })
    }
}

// Only the negotiated parameter sets may configure the decoders. Reject oversized
// coded frames even when a crop or the container advertises a tiny display size.
pub(super) fn avc_parameter_sets(mut data: &[u8]) -> Option<(&[u8], &[u8])> {
    let config = nal::parse_avcc_config(data).ok()?;
    let [sps] = config.sps_nals.as_slice() else {
        return None;
    };
    let [pps] = config.pps_nals.as_slice() else {
        return None;
    };
    let (4, NalUnitType::Pps) = (config.length_size, pps.nal_unit_type) else {
        return None;
    };
    let s = nal::parse_sps_info(sps).ok()?;
    if !matches!(
        (
            s.coded_width,
            s.coded_height,
            s.progressive,
            s.bit_depth_luma,
            s.reference_frames
        ),
        (1..=4096, 1..=2304, true, 8, 0..=16)
    ) {
        return None;
    }
    let _header = data.split_off(..5)?;
    if data.try_get_u8().ok()? & 0x1f != 1 {
        return None;
    }
    let sps_len = usize::from(data.try_get_u16().ok()?);
    let sps_raw = data.split_off(..sps_len)?;
    if data.try_get_u8().ok()? != 1 {
        return None;
    }
    let pps_len = usize::from(data.try_get_u16().ok()?);
    let pps_raw = data.split_off(..pps_len)?;
    Some((sps_raw, pps_raw))
}

fn avc(data: &[u8]) -> Option<Box<Avc>> {
    avc_parameter_sets(data)?;
    let config = nal::parse_avcc_config(data).ok()?;
    let [sps] = config.sps_nals.as_slice() else {
        return None;
    };
    let [pps] = config.pps_nals.as_slice() else {
        return None;
    };
    let mut decoder = Box::new(Avc::new());
    decoder.decode_nal(sps).ok()?;
    decoder.decode_nal(pps).ok()?;
    Some(decoder)
}

pub(super) fn hevc_parameter_sets(data: &[u8]) -> Option<[&[u8]; 3]> {
    let (header, mut arrays) = data.split_first_chunk::<23>()?;
    // Retina's hvcC has exactly one complete VPS, SPS and PPS, in order.
    let (1, 3, 3) = (header[0], header[21] & 3, header[22]) else {
        return None;
    };
    use rust_h265::NalUnitType::{Pps, Sps, Vps};
    let mut out = [&[][..]; 3];
    for (slot, (header, expected)) in out.iter_mut().zip([(0xa0, Vps), (0xa1, Sps), (0xa2, Pps)]) {
        arrays = arrays.strip_prefix(&[header, 0, 1])?;
        let len = arrays.try_get_u16().ok()?;
        let raw = arrays.split_off(..usize::from(len))?;
        let unit = rust_h265::parse_nal(raw)?;
        if unit.nal_unit_type != expected {
            return None;
        }
        *slot = raw;
    }
    arrays.is_empty().then_some(out)
}

fn hevc(data: &[u8]) -> Option<Box<Hevc>> {
    let sets = hevc_parameter_sets(data)?;
    let mut decoder = Box::new(Hevc::with_limits(rust_h265::DecodeLimits {
        max_picture_pixels: 9_437_184,
        max_picture_memory_bytes: 134_217_728,
    }));
    for raw in sets {
        let unit = rust_h265::parse_nal(raw)?;
        decoder.decode_nal(&unit).ok()?;
    }
    Some(decoder)
}

pub(super) fn build_annex_b_access_unit(
    video: &VideoStream,
    mut payload: &[u8],
    include_params: bool,
) -> Option<Vec<u8>> {
    let (_, extradata) = validate_stream_bounds(video)?;
    validate_units(payload)?;
    let codec = video.descriptor.codec;
    let mut out = Vec::with_capacity(payload.len() + 128);
    if include_params {
        match codec {
            MediaCodec::H264 => {
                let (sps, pps) = avc_parameter_sets(extradata)?;
                append_annex_b(&mut out, sps);
                append_annex_b(&mut out, pps);
            }
            MediaCodec::H265 => {
                for set in hevc_parameter_sets(extradata)? {
                    append_annex_b(&mut out, set);
                }
            }
            _ => return None,
        }
    }
    let mut has_slice = false;
    while !payload.is_empty() {
        let len = usize::try_from(payload.try_get_u32().ok()?).ok()?;
        let nal = payload.split_off(..len)?;
        if is_vcl_nal(codec, nal) {
            append_annex_b(&mut out, nal);
            has_slice = true;
        }
    }
    has_slice.then_some(out)
}

fn append_annex_b(out: &mut Vec<u8>, nal: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(nal);
}

fn is_vcl_nal(codec: MediaCodec, nal: &[u8]) -> bool {
    let Some(&first) = nal.first() else {
        return false;
    };
    match codec {
        MediaCodec::H264 => matches!(first & 0x1f, 1 | 5),
        MediaCodec::H265 => ((first >> 1) & 0x3f) < 32,
        _ => false,
    }
}

pub(super) fn nv12_to_planes(dimensions: VideoDimensions, mut data: Vec<u8>) -> Option<Planes> {
    let width = dimensions.width as usize;
    let height = dimensions.height as usize;
    let y_len = width.checked_mul(height)?;
    let uv_len = width.checked_mul(height / 2)?;
    if data.len() != y_len.checked_add(uv_len)? {
        return None;
    }
    let uv = data.split_off(y_len);
    let chroma = if width.is_multiple_of(2) && height.is_multiple_of(2) {
        let (u, v): (Vec<u8>, Vec<u8>) = uv
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[u_byte, v_byte]| (u_byte, v_byte))
            .unzip();
        Some([u, v])
    } else {
        None
    };
    Some(Planes {
        dimensions,
        y: data,
        chroma,
    })
}

// Both codec parsers accept truncated trailing NALs. Require a complete sample
// and cap the number of small NALs before their parsers allocate a vector.
fn validate_units(mut data: &[u8]) -> Option<()> {
    if !(1..=MAX_PACKET_PAYLOAD_BYTES).contains(&data.len()) {
        return None;
    }
    for _ in 0..256 {
        let size = data.try_get_u32().ok()?;
        data.split_off(..usize::try_from(std::num::NonZeroU32::new(size)?.get()).ok()?)?;
        if data.is_empty() {
            return Some(());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{MAX_PACKET_PAYLOAD_BYTES, hevc, validate_units};

    // @REQ-SEC-009 @REQ-ING-003
    #[test]
    fn reject_partial_or_oversized_access_units_before_parsing() {
        let unit = [0, 0, 0, 1, 0x65];
        assert!(validate_units(&unit.repeat(256)).is_some());
        assert!(validate_units(&unit.repeat(257)).is_none());
        for bytes in [&[][..], &[0, 0, 0, 0], &[0, 0, 0], &[0, 0, 0, 2, 1]] {
            assert!(validate_units(bytes).is_none());
        }
        let mut bytes = vec![0; MAX_PACKET_PAYLOAD_BYTES];
        bytes[..4].copy_from_slice(&((MAX_PACKET_PAYLOAD_BYTES - 4) as u32).to_be_bytes());
        assert!(validate_units(&bytes).is_some());
        bytes.extend_from_slice(&unit);
        assert!(validate_units(&bytes).is_none());
    }

    // @REQ-SEC-009
    #[test]
    fn hevc_configuration_is_not_a_picture_channel() {
        let mut config = vec![1; 23];
        config[21] = 3;
        config[22] = 3;
        // A prefix SEI passed off as a VPS.
        config.extend_from_slice(&[160, 0, 1, 0, 3, 78, 1, 128]);
        for len in 0..=config.len() {
            assert!(hevc(&config[..len]).is_none());
        }
        config[22] = 0;
        assert!(hevc(&config[..23]).is_none());
    }

    // @REQ-ING-003 @REQ-SEC-009
    #[test]
    #[allow(clippy::expect_used)]
    fn cpu_decoder_rejects_mismatched_descriptor_dimensions() {
        use super::{CpuDecoder, EncodedPacket, MediaCodec, VideoDimensions, VideoStream};
        use crate::StreamDescriptor;
        use base64::{Engine, engine::general_purpose::STANDARD};
        use corvette_domain::{CameraId, StreamRole};
        use std::sync::Arc;

        let sps = STANDARD
            .decode("Z0LACtkJbARAAAADAEAAAAMBA8SJkg==")
            .expect("sps");
        let pps = STANDARD.decode("aMuDyyA=").expect("pps");
        let mut avcc = vec![1, 66, 192, 10, 255, 225, 0, sps.len() as u8];
        avcc.extend(sps);
        avcc.extend([1, 0, pps.len() as u8]);
        avcc.extend(pps);
        let idr = STANDARD.decode("ZYiEBTyYoAA/vyddeA==").expect("idr");
        let mut payload = (idr.len() as u32).to_be_bytes().to_vec();
        payload.extend(idr);

        let video = Arc::new(VideoStream {
            parameters: None,
            start_unix_us: 0,
            descriptor: StreamDescriptor {
                codec: MediaCodec::H264,
                dimensions: Some(VideoDimensions::new(64, 32).expect("dims")),
                clock_rate: 90_000,
                extradata: avcc.into(),
            },
        });
        let pkt = EncodedPacket {
            camera_id: CameraId::new("door").expect("id"),
            role: StreamRole::Detect,
            codec: MediaCodec::H264,
            video: Some(video),
            pts_us: 0,
            dts_us: 0,
            is_keyframe: true,
            payload: payload.into(),
        };
        assert!(CpuDecoder::default().push_picture(&pkt).is_err());
    }
}
