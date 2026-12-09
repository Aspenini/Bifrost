use super::*;
use crate::encode::{crc32, png, ppm};

#[test]
fn pixel_formats_round_trip_at_their_precision() {
    let color = Rgba([0xf8, 0xfc, 0xf8, 0x80]);
    for format in [
        PixelFormat::Rgba8888,
        PixelFormat::Bgra8888,
        PixelFormat::Rgb888,
        PixelFormat::Rgb565,
        PixelFormat::Xrgb1555,
    ] {
        let mut bytes = [0; 4];
        format.encode(color, &mut bytes);
        let back = format.decode(&bytes);
        let alpha = if format.bytes_per_pixel() == 4 {
            0x80
        } else {
            255
        };
        let green = if format == PixelFormat::Xrgb1555 {
            0xff
        } else {
            0xfc
        };
        let full = |v: u8| {
            if format.bytes_per_pixel() == 2 {
                0xff
            } else {
                v
            }
        };
        assert_eq!(
            back,
            Rgba([full(0xf8), full(green), full(0xf8), alpha]),
            "{format:?}"
        );
    }
    // Full scale expands to 255 and zero stays zero.
    assert_eq!(PixelFormat::Rgb565.decode(&[0xff, 0xff]), Rgba::WHITE);
    assert_eq!(PixelFormat::Xrgb1555.decode(&[0, 0x80]), Rgba::BLACK);
    let mut luma = [0];
    PixelFormat::L8.encode(Rgba([255, 0, 0, 255]), &mut luma);
    assert_eq!(luma, [76]);
}

#[test]
fn framebuffers_fill_blit_convert_and_scale() {
    assert!(Framebuffer::new(0, 4, PixelFormat::L8).is_err());
    assert!(Framebuffer::new(MAX_DIMENSION + 1, 1, PixelFormat::L8).is_err());
    assert_eq!(
        Framebuffer::from_data(2, 2, PixelFormat::L8, vec![0; 3]),
        Err(FramebufferError::DataLength {
            expected: 4,
            found: 3
        })
    );
    let mut frame = Framebuffer::new(4, 3, PixelFormat::Rgb565).unwrap();
    frame.fill(Rect::new(2, 1, 10, 10), Rgba::WHITE);
    assert_eq!(frame.pixel(3, 2), Some(Rgba::WHITE));
    assert_eq!(frame.pixel(1, 2), Some(Rgba::BLACK));
    assert_eq!(frame.pixel(4, 0), None);
    let mut target = Framebuffer::new(4, 3, PixelFormat::Rgba8888).unwrap();
    assert!(target.blit(&frame, Rect::new(2, 1, 2, 2), 0, 0));
    assert_eq!(target.pixel(1, 1), Some(Rgba::WHITE));
    assert!(!target.blit(&frame, Rect::new(3, 0, 2, 1), 0, 0));
    let converted = frame.convert(PixelFormat::L8);
    assert_eq!(converted.data()[11], 255);
    let scaled = frame.scaled(2).unwrap();
    assert_eq!((scaled.width(), scaled.height()), (8, 6));
    assert_eq!(scaled.pixel(7, 5), Some(Rgba::WHITE));
    assert_eq!(scaled.pixel(3, 5), Some(Rgba::BLACK));
}

fn screen() -> Command {
    Command::CreateImage {
        image: ImageId(1),
        width: 4,
        height: 2,
        format: PixelFormat::Rgba8888,
    }
}

#[test]
fn command_lists_are_validated_before_execution() {
    let reject = |commands: Vec<Command>| {
        let mut list = CommandList::new();
        for command in commands {
            list.push(command);
        }
        let mut images = ImageShapes::new();
        let error = list.validate(&mut images).unwrap_err();
        assert!(
            images.is_empty(),
            "failed validation leaves the shapes alone"
        );
        error
    };
    let unknown = reject(vec![Command::Present { image: ImageId(9) }]);
    assert_eq!(unknown.kind, CommandErrorKind::UnknownImage(ImageId(9)));
    assert_eq!(
        reject(vec![screen(), screen()]).kind,
        CommandErrorKind::DuplicateImage(ImageId(1))
    );
    let upload = reject(vec![
        screen(),
        Command::Upload {
            image: ImageId(1),
            rect: Rect::new(0, 0, 2, 2),
            data: vec![0; 15],
        },
    ]);
    assert_eq!(
        (upload.index, upload.kind),
        (
            1,
            CommandErrorKind::DataLength {
                expected: 16,
                found: 15
            }
        )
    );
    assert!(matches!(
        reject(vec![
            screen(),
            Command::Blit {
                source: ImageId(1),
                from: Rect::new(0, 0, 4, 2),
                target: ImageId(1),
                x: 1,
                y: 0,
            },
        ])
        .kind,
        CommandErrorKind::OutOfBounds(_)
    ));
    assert!(matches!(
        reject(vec![
            screen(),
            Command::DestroyImage { image: ImageId(1) },
            Command::Clear {
                image: ImageId(1),
                color: Rgba::WHITE
            },
        ])
        .kind,
        CommandErrorKind::UnknownImage(_)
    ));
    assert!(matches!(
        reject(vec![Command::CreateImage {
            image: ImageId(2),
            width: 0,
            height: 1,
            format: PixelFormat::L8
        }])
        .kind,
        CommandErrorKind::Framebuffer(_)
    ));
}

#[test]
fn the_software_backend_executes_and_presents() {
    let mut backend = SoftwareBackend::new();
    let mut list = CommandList::new();
    list.push(screen())
        .push(Command::Clear {
            image: ImageId(1),
            color: Rgba([10, 20, 30, 255]),
        })
        .push(Command::Upload {
            image: ImageId(1),
            rect: Rect::new(1, 1, 1, 1),
            data: vec![1, 2, 3, 4],
        })
        .push(Command::FillRect {
            image: ImageId(1),
            rect: Rect::new(3, 0, 1, 2),
            color: Rgba::WHITE,
        })
        .push(Command::Blit {
            source: ImageId(1),
            from: Rect::new(1, 1, 1, 1),
            target: ImageId(1),
            x: 0,
            y: 0,
        })
        .push(Command::Present { image: ImageId(1) });
    backend.execute(list).unwrap();
    let frame = backend.presented().unwrap();
    assert_eq!(frame.pixel(0, 0), Some(Rgba([1, 2, 3, 4])));
    assert_eq!(frame.pixel(1, 1), Some(Rgba([1, 2, 3, 4])));
    assert_eq!(frame.pixel(2, 1), Some(Rgba([10, 20, 30, 255])));
    assert_eq!(frame.pixel(3, 0), Some(Rgba::WHITE));
    assert_eq!(backend.frames(), 1);
    // The next list sees the image created by the previous one.
    let mut next = CommandList::new();
    next.push(Command::Present { image: ImageId(1) });
    backend.execute(next).unwrap();
    let mut invalid = CommandList::new();
    invalid.push(screen());
    assert!(matches!(
        backend.execute(invalid),
        Err(ExecuteError::Invalid(_))
    ));
    assert_eq!(backend.frames(), 2);
}

/// Reads a PNG written by [`png`] back into RGBA rows, checking every chunk CRC.
fn decode_stored_png(file: &[u8]) -> (u32, u32, Vec<u8>) {
    assert_eq!(&file[..8], b"\x89PNG\r\n\x1a\n");
    let mut at = 8;
    let (mut width, mut height, mut zlib) = (0, 0, Vec::new());
    while at < file.len() {
        let len = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        let body = &file[at + 4..at + 8 + len];
        let crc = u32::from_be_bytes(file[at + 8 + len..at + 12 + len].try_into().unwrap());
        assert_eq!(crc32(body), crc);
        match &body[..4] {
            b"IHDR" => {
                width = u32::from_be_bytes(body[4..8].try_into().unwrap());
                height = u32::from_be_bytes(body[8..12].try_into().unwrap());
                assert_eq!(&body[12..17], &[8, 6, 0, 0, 0]);
            }
            b"IDAT" => zlib.extend_from_slice(&body[4..]),
            b"IEND" => break,
            _ => panic!("unexpected chunk"),
        }
        at += 12 + len;
    }
    assert_eq!(u16::from_be_bytes([zlib[0], zlib[1]]) % 31, 0);
    let mut raw = Vec::new();
    let mut at = 2;
    loop {
        let last = zlib[at] & 1 != 0;
        assert_eq!(zlib[at] >> 1, 0, "stored block");
        let len = u16::from_le_bytes([zlib[at + 1], zlib[at + 2]]);
        let nlen = u16::from_le_bytes([zlib[at + 3], zlib[at + 4]]);
        assert_eq!(len, !nlen);
        raw.extend_from_slice(&zlib[at + 5..at + 5 + len as usize]);
        at += 5 + len as usize;
        if last {
            break;
        }
    }
    let mut pixels = Vec::new();
    for row in raw.chunks(width as usize * 4 + 1) {
        assert_eq!(row[0], 0);
        pixels.extend_from_slice(&row[1..]);
    }
    (width, height, pixels)
}

#[test]
fn frames_encode_as_ppm_and_png() {
    assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    let mut frame = Framebuffer::new(3, 2, PixelFormat::Rgb565).unwrap();
    frame.set_pixel(2, 1, Rgba::WHITE);
    let ppm = ppm(&frame);
    assert!(ppm.starts_with(b"P6\n3 2\n255\n"));
    assert_eq!(ppm.len(), 11 + 18);
    assert_eq!(&ppm[ppm.len() - 3..], &[255, 255, 255]);
    let (width, height, pixels) = decode_stored_png(&png(&frame));
    assert_eq!((width, height), (3, 2));
    assert_eq!(pixels, frame.convert(PixelFormat::Rgba8888).data());
    // Images larger than one stored block span several blocks.
    let large = Framebuffer::new(200, 100, PixelFormat::L8).unwrap();
    let (_, _, pixels) = decode_stored_png(&png(&large));
    assert_eq!(pixels.len(), 200 * 100 * 4);
}
