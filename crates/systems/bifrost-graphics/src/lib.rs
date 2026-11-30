//! Optional graphics infrastructure: framebuffers, pixel formats and a validated command
//! representation that frontends produce and backends consume.
//!
//! A machine's video hardware is a graphics *frontend*: it turns guest state into a
//! [`CommandList`] of image creation, uploads, clears, blits and presents. The list is checked
//! once by [`CommandList::validate`], so a [`GraphicsBackend`] executes only commands whose
//! images exist and whose rectangles and data fit. [`SoftwareBackend`] executes them on the
//! CPU, and [`encode`] writes presented frames as PPM or PNG.
#![no_std]

extern crate alloc;

use alloc::{collections::BTreeMap, vec, vec::Vec};
use core::fmt;

pub mod encode;

/// The layout of one pixel in memory.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PixelFormat {
    /// Red, green, blue, alpha; one byte each.
    Rgba8888,
    /// Blue, green, red, alpha; one byte each.
    Bgra8888,
    /// Red, green, blue; one byte each.
    Rgb888,
    /// Little-endian 16-bit `rrrrrggggggbbbbb`.
    Rgb565,
    /// Little-endian 16-bit `xrrrrrgggggbbbbb`, with the top bit ignored.
    Xrgb1555,
    /// One byte of luminance.
    L8,
}

impl PixelFormat {
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgba8888 | Self::Bgra8888 => 4,
            Self::Rgb888 => 3,
            Self::Rgb565 | Self::Xrgb1555 => 2,
            Self::L8 => 1,
        }
    }

    /// Expands 5- and 6-bit channels by repeating their high bits, so full scale maps to 255.
    pub fn decode(self, pixel: &[u8]) -> Rgba {
        let expand5 = |v: u16| ((v << 3) | (v >> 2)) as u8;
        let expand6 = |v: u16| ((v << 2) | (v >> 4)) as u8;
        match self {
            Self::Rgba8888 => Rgba([pixel[0], pixel[1], pixel[2], pixel[3]]),
            Self::Bgra8888 => Rgba([pixel[2], pixel[1], pixel[0], pixel[3]]),
            Self::Rgb888 => Rgba([pixel[0], pixel[1], pixel[2], 255]),
            Self::Rgb565 => {
                let v = u16::from_le_bytes([pixel[0], pixel[1]]);
                Rgba([
                    expand5(v >> 11),
                    expand6((v >> 5) & 0x3f),
                    expand5(v & 0x1f),
                    255,
                ])
            }
            Self::Xrgb1555 => {
                let v = u16::from_le_bytes([pixel[0], pixel[1]]);
                Rgba([
                    expand5((v >> 10) & 0x1f),
                    expand5((v >> 5) & 0x1f),
                    expand5(v & 0x1f),
                    255,
                ])
            }
            Self::L8 => Rgba([pixel[0], pixel[0], pixel[0], 255]),
        }
    }

    /// Writes `color`, truncating channels to the format's precision. `L8` uses the
    /// Rec. 601 luma weights.
    pub fn encode(self, color: Rgba, pixel: &mut [u8]) {
        let [r, g, b, a] = color.0;
        match self {
            Self::Rgba8888 => pixel[..4].copy_from_slice(&[r, g, b, a]),
            Self::Bgra8888 => pixel[..4].copy_from_slice(&[b, g, r, a]),
            Self::Rgb888 => pixel[..3].copy_from_slice(&[r, g, b]),
            Self::Rgb565 => {
                let v = (u16::from(r >> 3) << 11) | (u16::from(g >> 2) << 5) | u16::from(b >> 3);
                pixel[..2].copy_from_slice(&v.to_le_bytes());
            }
            Self::Xrgb1555 => {
                let v = (u16::from(r >> 3) << 10) | (u16::from(g >> 3) << 5) | u16::from(b >> 3);
                pixel[..2].copy_from_slice(&v.to_le_bytes());
            }
            Self::L8 => {
                let luma = (299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b)) / 1000;
                pixel[0] = luma as u8;
            }
        }
    }
}

/// An 8-bit-per-channel color.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Rgba(pub [u8; 4]);

impl Rgba {
    pub const BLACK: Self = Self([0, 0, 0, 255]);
    pub const WHITE: Self = Self([255, 255, 255, 255]);
}

/// A rectangle in pixels.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Whether the rectangle lies inside an image of the given size.
    pub const fn fits(self, width: u32, height: u32) -> bool {
        self.x as u64 + self.width as u64 <= width as u64
            && self.y as u64 + self.height as u64 <= height as u64
    }
}

/// A framebuffer shape that cannot be allocated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FramebufferError {
    /// Zero-sized, or larger than 16384 pixels on a side.
    Size { width: u32, height: u32 },
    /// The supplied bytes do not match the shape.
    DataLength { expected: usize, found: usize },
}

impl fmt::Display for FramebufferError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Size { width, height } => {
                write!(
                    formatter,
                    "{width}x{height} is not a valid framebuffer size"
                )
            }
            Self::DataLength { expected, found } => {
                write!(
                    formatter,
                    "expected {expected} bytes of pixels, found {found}"
                )
            }
        }
    }
}

impl core::error::Error for FramebufferError {}

/// The largest width or height a framebuffer may have.
pub const MAX_DIMENSION: u32 = 16384;

/// Tightly packed pixels, rows top to bottom.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Framebuffer {
    width: u32,
    height: u32,
    format: PixelFormat,
    data: Vec<u8>,
}

impl Framebuffer {
    /// A framebuffer cleared to zero bytes.
    pub fn new(width: u32, height: u32, format: PixelFormat) -> Result<Self, FramebufferError> {
        let len = Self::byte_len(width, height, format)?;
        Ok(Self {
            width,
            height,
            format,
            data: vec![0; len],
        })
    }

    pub fn from_data(
        width: u32,
        height: u32,
        format: PixelFormat,
        data: Vec<u8>,
    ) -> Result<Self, FramebufferError> {
        let expected = Self::byte_len(width, height, format)?;
        if data.len() != expected {
            return Err(FramebufferError::DataLength {
                expected,
                found: data.len(),
            });
        }
        Ok(Self {
            width,
            height,
            format,
            data,
        })
    }

    fn byte_len(width: u32, height: u32, format: PixelFormat) -> Result<usize, FramebufferError> {
        if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
            return Err(FramebufferError::Size { width, height });
        }
        Ok(width as usize * height as usize * format.bytes_per_pixel())
    }

    pub const fn width(&self) -> u32 {
        self.width
    }

    pub const fn height(&self) -> u32 {
        self.height
    }

    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    pub const fn stride(&self) -> usize {
        self.width as usize * self.format.bytes_per_pixel()
    }

    fn offset(&self, x: u32, y: u32) -> Option<usize> {
        (x < self.width && y < self.height)
            .then(|| y as usize * self.stride() + x as usize * self.format.bytes_per_pixel())
    }

    pub fn pixel(&self, x: u32, y: u32) -> Option<Rgba> {
        let offset = self.offset(x, y)?;
        Some(self.format.decode(&self.data[offset..]))
    }

    /// Sets one pixel and reports whether it was inside the framebuffer.
    pub fn set_pixel(&mut self, x: u32, y: u32, color: Rgba) -> bool {
        match self.offset(x, y) {
            Some(offset) => {
                self.format.encode(color, &mut self.data[offset..]);
                true
            }
            None => false,
        }
    }

    /// Fills the part of `rect` that lies inside the framebuffer.
    pub fn fill(&mut self, rect: Rect, color: Rgba) {
        let mut pixel = [0; 4];
        let size = self.format.bytes_per_pixel();
        self.format.encode(color, &mut pixel);
        let x_end = rect.x.saturating_add(rect.width).min(self.width);
        let y_end = rect.y.saturating_add(rect.height).min(self.height);
        for y in rect.y..y_end {
            for x in rect.x..x_end {
                let offset = y as usize * self.stride() + x as usize * size;
                self.data[offset..offset + size].copy_from_slice(&pixel[..size]);
            }
        }
    }

    /// Copies `source`'s pixels in `from` to `(x, y)`, converting formats. Both rectangles
    /// must fit; nothing is copied otherwise.
    pub fn blit(&mut self, source: &Self, from: Rect, x: u32, y: u32) -> bool {
        let to = Rect::new(x, y, from.width, from.height);
        if !from.fits(source.width, source.height) || !to.fits(self.width, self.height) {
            return false;
        }
        let same = source.format == self.format;
        let size = self.format.bytes_per_pixel();
        for row in 0..from.height {
            if same {
                let start = source.offset(from.x, from.y + row).unwrap_or_default();
                let target = self.offset(x, y + row).unwrap_or_default();
                let len = from.width as usize * size;
                self.data[target..target + len].copy_from_slice(&source.data[start..start + len]);
            } else {
                for column in 0..from.width {
                    let color = source
                        .pixel(from.x + column, from.y + row)
                        .unwrap_or_default();
                    self.set_pixel(x + column, y + row, color);
                }
            }
        }
        true
    }

    /// A copy in another format.
    pub fn convert(&self, format: PixelFormat) -> Self {
        let mut out = Self::new(self.width, self.height, format).expect("same valid size");
        out.blit(self, Rect::new(0, 0, self.width, self.height), 0, 0);
        out
    }

    /// Nearest-neighbour enlargement by whole factors, for display and screenshots.
    pub fn scaled(&self, factor: u32) -> Result<Self, FramebufferError> {
        let width = self.width.saturating_mul(factor);
        let height = self.height.saturating_mul(factor);
        let mut out = Self::new(width, height, self.format)?;
        let size = self.format.bytes_per_pixel();
        for y in 0..height {
            for x in 0..width {
                let from = self.offset(x / factor, y / factor).unwrap_or_default();
                let to = out.offset(x, y).unwrap_or_default();
                out.data[to..to + size].copy_from_slice(&self.data[from..from + size]);
            }
        }
        Ok(out)
    }
}

/// Names an image within a command stream.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ImageId(pub u32);

/// A graphics operation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    CreateImage {
        image: ImageId,
        width: u32,
        height: u32,
        format: PixelFormat,
    },
    DestroyImage {
        image: ImageId,
    },
    /// Replaces the pixels in `rect` with tightly packed `data` in the image's format.
    Upload {
        image: ImageId,
        rect: Rect,
        data: Vec<u8>,
    },
    Clear {
        image: ImageId,
        color: Rgba,
    },
    FillRect {
        image: ImageId,
        rect: Rect,
        color: Rgba,
    },
    Blit {
        source: ImageId,
        from: Rect,
        target: ImageId,
        x: u32,
        y: u32,
    },
    /// Makes the image the frame that the display shows.
    Present {
        image: ImageId,
    },
}

/// The first invalid command of a list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandError {
    pub index: usize,
    pub kind: CommandErrorKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommandErrorKind {
    UnknownImage(ImageId),
    DuplicateImage(ImageId),
    Framebuffer(FramebufferError),
    OutOfBounds(Rect),
    DataLength { expected: usize, found: usize },
}

impl fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "command {}: {:?}", self.index, self.kind)
    }
}

impl core::error::Error for CommandError {}

/// A sequence of commands, validated against the images that exist before it runs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommandList {
    commands: Vec<Command>,
}

/// Image shapes known to a validator or backend.
pub type ImageShapes = BTreeMap<ImageId, (u32, u32, PixelFormat)>;

/// A command list that has passed validation against a set of images.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedCommands {
    commands: Vec<Command>,
}

impl ValidatedCommands {
    pub fn commands(&self) -> &[Command] {
        &self.commands
    }
}

impl CommandList {
    pub const fn new() -> Self {
        Self {
            commands: Vec::new(),
        }
    }

    pub fn push(&mut self, command: Command) -> &mut Self {
        self.commands.push(command);
        self
    }

    pub fn commands(&self) -> &[Command] {
        &self.commands
    }

    /// Checks every command against `images`, updated as creations and destructions in the
    /// list take effect. On success `images` holds the shapes after the whole list.
    pub fn validate(self, images: &mut ImageShapes) -> Result<ValidatedCommands, CommandError> {
        let mut shapes = images.clone();
        for (index, command) in self.commands.iter().enumerate() {
            let error = |kind| CommandError { index, kind };
            let shape = |shapes: &ImageShapes, image: ImageId| {
                shapes
                    .get(&image)
                    .copied()
                    .ok_or(error(CommandErrorKind::UnknownImage(image)))
            };
            match *command {
                Command::CreateImage {
                    image,
                    width,
                    height,
                    format,
                } => {
                    Framebuffer::byte_len(width, height, format)
                        .map_err(|e| error(CommandErrorKind::Framebuffer(e)))?;
                    if shapes.insert(image, (width, height, format)).is_some() {
                        return Err(error(CommandErrorKind::DuplicateImage(image)));
                    }
                }
                Command::DestroyImage { image } => {
                    shape(&shapes, image)?;
                    shapes.remove(&image);
                }
                Command::Upload {
                    image,
                    rect,
                    ref data,
                } => {
                    let (width, height, format) = shape(&shapes, image)?;
                    if !rect.fits(width, height) {
                        return Err(error(CommandErrorKind::OutOfBounds(rect)));
                    }
                    let expected =
                        rect.width as usize * rect.height as usize * format.bytes_per_pixel();
                    if data.len() != expected {
                        return Err(error(CommandErrorKind::DataLength {
                            expected,
                            found: data.len(),
                        }));
                    }
                }
                Command::Clear { image, .. } | Command::Present { image } => {
                    shape(&shapes, image)?;
                }
                Command::FillRect { image, rect, .. } => {
                    let (width, height, _) = shape(&shapes, image)?;
                    if !rect.fits(width, height) {
                        return Err(error(CommandErrorKind::OutOfBounds(rect)));
                    }
                }
                Command::Blit {
                    source,
                    from,
                    target,
                    x,
                    y,
                } => {
                    let (sw, sh, _) = shape(&shapes, source)?;
                    let (tw, th, _) = shape(&shapes, target)?;
                    let to = Rect::new(x, y, from.width, from.height);
                    if !from.fits(sw, sh) {
                        return Err(error(CommandErrorKind::OutOfBounds(from)));
                    }
                    if !to.fits(tw, th) {
                        return Err(error(CommandErrorKind::OutOfBounds(to)));
                    }
                }
            }
        }
        *images = shapes;
        Ok(ValidatedCommands {
            commands: self.commands,
        })
    }
}

/// A backend failure that validation cannot rule out, such as a lost device.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackendError(pub alloc::string::String);

impl fmt::Display for BackendError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl core::error::Error for BackendError {}

/// Executes validated commands.
pub trait GraphicsBackend {
    /// The images that exist, for validating the next list.
    fn images(&self) -> ImageShapes;

    fn submit(&mut self, commands: &ValidatedCommands) -> Result<(), BackendError>;

    /// Validates and submits in one step.
    fn execute(&mut self, list: CommandList) -> Result<(), ExecuteError> {
        let mut images = self.images();
        let commands = list.validate(&mut images).map_err(ExecuteError::Invalid)?;
        self.submit(&commands).map_err(ExecuteError::Backend)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExecuteError {
    Invalid(CommandError),
    Backend(BackendError),
}

impl fmt::Display for ExecuteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(error) => error.fmt(formatter),
            Self::Backend(error) => error.fmt(formatter),
        }
    }
}

impl core::error::Error for ExecuteError {}

/// Executes commands on the CPU.
#[derive(Clone, Debug, Default)]
pub struct SoftwareBackend {
    images: BTreeMap<ImageId, Framebuffer>,
    presented: Option<ImageId>,
    frames: u64,
}

impl SoftwareBackend {
    pub const fn new() -> Self {
        Self {
            images: BTreeMap::new(),
            presented: None,
            frames: 0,
        }
    }

    pub fn image(&self, image: ImageId) -> Option<&Framebuffer> {
        self.images.get(&image)
    }

    /// The most recently presented image, if it still exists.
    pub fn presented(&self) -> Option<&Framebuffer> {
        self.images.get(&self.presented?)
    }

    /// How many presents have run.
    pub const fn frames(&self) -> u64 {
        self.frames
    }
}

impl GraphicsBackend for SoftwareBackend {
    fn images(&self) -> ImageShapes {
        self.images
            .iter()
            .map(|(&id, image)| (id, (image.width, image.height, image.format)))
            .collect()
    }

    fn submit(&mut self, commands: &ValidatedCommands) -> Result<(), BackendError> {
        let missing = |image: ImageId| BackendError(alloc::format!("image {} is missing", image.0));
        for command in &commands.commands {
            match *command {
                Command::CreateImage {
                    image,
                    width,
                    height,
                    format,
                } => {
                    let framebuffer = Framebuffer::new(width, height, format)
                        .map_err(|e| BackendError(alloc::format!("{e}")))?;
                    self.images.insert(image, framebuffer);
                }
                Command::DestroyImage { image } => {
                    self.images.remove(&image);
                }
                Command::Upload {
                    image,
                    rect,
                    ref data,
                } => {
                    let target = self.images.get_mut(&image).ok_or_else(|| missing(image))?;
                    let row = rect.width as usize * target.format.bytes_per_pixel();
                    for line in 0..rect.height {
                        let to = target
                            .offset(rect.x, rect.y + line)
                            .ok_or_else(|| missing(image))?;
                        let from = line as usize * row;
                        target.data[to..to + row].copy_from_slice(&data[from..from + row]);
                    }
                }
                Command::Clear { image, color } => {
                    let target = self.images.get_mut(&image).ok_or_else(|| missing(image))?;
                    let all = Rect::new(0, 0, target.width, target.height);
                    target.fill(all, color);
                }
                Command::FillRect { image, rect, color } => {
                    self.images
                        .get_mut(&image)
                        .ok_or_else(|| missing(image))?
                        .fill(rect, color);
                }
                Command::Blit {
                    source,
                    from,
                    target,
                    x,
                    y,
                } => {
                    if source == target {
                        // Overlapping copies read the image as it was before the blit.
                        let image = self
                            .images
                            .get_mut(&target)
                            .ok_or_else(|| missing(target))?;
                        let copy = image.clone();
                        image.blit(&copy, from, x, y);
                    } else {
                        let copy = self.images.remove(&source).ok_or_else(|| missing(source))?;
                        let done = self
                            .images
                            .get_mut(&target)
                            .map(|image| image.blit(&copy, from, x, y));
                        self.images.insert(source, copy);
                        done.ok_or_else(|| missing(target))?;
                    }
                }
                Command::Present { image } => {
                    self.presented = Some(image);
                    self.frames += 1;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
