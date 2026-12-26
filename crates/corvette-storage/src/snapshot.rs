//! One clean RGB frame per selected object. Never persist rendered variants.
use crate::{
    StorageError,
    segment_file::{camera_dir, stage},
};
use corvette_domain::{BoundingBox, CameraId};
use image_webp::{ColorType, EncoderParams, WebPDecoder, WebPEncoder};
use std::{fs, io, path::Path, sync::Arc};

/// The winning observation, for the caller's event index, not a disk sidecar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameInfo {
    pub time_us: i64,
    pub score: f32,
    pub bbox: BoundingBox,
}

/// Largest accepted picture (1080p). Check it before converting a frame.
pub const MAX_PIXELS: usize = 2_073_600;

struct Candidate {
    info: FrameInfo,
    width: u32,
    height: u32,
    rgb: Arc<[u8]>,
}

impl Candidate {
    fn encode(&self, out: &mut tempfile::NamedTempFile, quality: u8) -> io::Result<()> {
        let mut encoder = WebPEncoder::new(out);
        let mut params = EncoderParams::default();
        params.use_lossy = quality < 100;
        params.lossy_quality = quality;
        encoder.set_params(params);
        encoder
            .encode(&self.rgb, self.width, self.height, ColorType::Rgb8)
            .map_err(io::Error::other)
    }
}

/// RGB8 bytes of an accepted picture size.
fn rgb_len((width, height): (u32, u32)) -> Option<usize> {
    let valid =
        matches!((width, height), (1..=4096, 1..=4096)) && (width * height) as usize <= MAX_PIXELS;
    valid.then(|| (width * height * 3) as usize)
}

/// A stored clean image, tightly packed RGB8.
#[derive(Debug, PartialEq, Eq)]
pub struct Picture {
    pub size: (u32, u32),
    pub rgb: Vec<u8>,
}

/// An image can expire between its index lookup and any later step.
fn present<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Blocking. None when the image has expired or was never completed. The size
/// is checked before any pixel buffer is allocated.
pub fn open(
    root: &Path,
    camera: &CameraId,
    object: &CameraId,
) -> Result<Option<Picture>, StorageError> {
    let path = camera_dir(root, camera)?.join(file_name(camera, object));
    let invalid = || StorageError::InvalidConfig("invalid stored snapshot".into());
    let Some(info) = present(fs::symlink_metadata(&path))? else {
        return Ok(None);
    };
    if !info.is_file() {
        return Err(invalid());
    }
    let Some(file) = present(fs::File::open(&path))? else {
        return Ok(None);
    };
    let mut decoder = WebPDecoder::new(io::BufReader::new(file)).map_err(|_| invalid())?;
    let size = decoder.dimensions();
    // An alpha channel needs a larger buffer than the clean RGB we store.
    let length = rgb_len(size)
        .filter(|length| decoder.output_buffer_size() == Some(*length))
        .ok_or_else(invalid)?;
    let mut rgb = vec![0; length];
    decoder.read_image(&mut rgb).map_err(|_| invalid())?;
    Ok(Some(Picture { size, rgb }))
}

pub(crate) fn file_name(camera: &CameraId, object: &CameraId) -> String {
    format!("{camera}-{object}-clean.webp")
}

/// Allocate only for an enabled event. Frames may be shared across tracks.
pub struct BestSnapshot {
    camera: CameraId,
    object: CameraId,
    quality: u8,
    best: Option<Candidate>,
}

impl BestSnapshot {
    pub fn new(camera: CameraId, object: CameraId, quality: u8) -> Result<Self, StorageError> {
        if !(1..=100).contains(&quality) {
            return Err(StorageError::InvalidConfig(
                "snapshot quality outside 1..=100".into(),
            ));
        }
        Ok(Self {
            camera,
            object,
            quality,
            best: None,
        })
    }

    pub fn camera(&self) -> &CameraId {
        &self.camera
    }

    pub fn object(&self) -> &CameraId {
        &self.object
    }

    /// The current winner, if any.
    pub fn info(&self) -> Option<FrameInfo> {
        self.best.as_ref().map(|frame| frame.info)
    }

    /// Accept tightly packed RGB8. First arrival wins ties. Bounds precede
    /// arithmetic: each retained buffer is at most 1920 × 1080 × 3 bytes.
    pub fn consider(
        &mut self,
        info: FrameInfo,
        (width, height): (u32, u32),
        rgb: Arc<[u8]>,
    ) -> Result<bool, StorageError> {
        if info.time_us < 0 || !(0.0..=1.).contains(&info.score) {
            return Err(StorageError::InvalidConfig(
                "invalid snapshot observation".into(),
            ));
        }
        if rgb_len((width, height)) != Some(rgb.len()) {
            return Err(StorageError::InvalidConfig(
                "invalid snapshot RGB frame".into(),
            ));
        }
        if self
            .best
            .as_ref()
            .is_some_and(|old| info.score <= old.info.score)
        {
            return Ok(false);
        }
        self.best = Some(Candidate {
            info,
            width,
            height,
            rgb,
        });
        Ok(true)
    }

    /// Blocking finalization. Publish once, never replace an existing snapshot.
    /// An empty selection creates no file or directory. Quality 100 is lossless.
    pub fn publish(&self, root: &Path) -> Result<Option<FrameInfo>, StorageError> {
        let Some(frame) = &self.best else {
            return Ok(None);
        };
        let dir = camera_dir(root, &self.camera)?;
        fs::create_dir_all(&dir)?;
        let path = dir.join(file_name(&self.camera, &self.object));
        let temp = stage(&dir, |out| frame.encode(out, self.quality))?;
        temp.persist_noclobber(path).map_err(|e| e.error)?;
        #[cfg(unix)]
        fs::File::open(dir)?.sync_all()?;
        Ok(Some(frame.info))
    }
}
