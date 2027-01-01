// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Which images and PDFs the API takes. A session that stored another would fail at every later
//! request.

use base64::{DecodeError, Engine as _, engine::general_purpose::STANDARD};
use imagesize::ImageError;

/// The largest image: 10 MB in base64, the most the API takes.
pub(crate) const MOST_IMAGE: u64 = 7_500_000;
/// The most pixels of a side of an image. The API takes 8000, but not when a request has more than
/// 20 images, those of earlier turns included. An entry is never changed, so an image over the
/// lower limit would block the session once there are that many.
const MOST_PIXELS: usize = 3000;
/// The side to which Claude scales down a larger image.
const SCALED_TO: usize = 2576;
/// The largest PDF.
pub(crate) const MOST_PDF: u64 = 20_000_000;
/// The type of a PDF.
pub(crate) const PDF: &str = "application/pdf";

/// Why the API would not take an image or a PDF.
#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    /// It is not in base64.
    #[error("not base64")]
    Base64(#[from] DecodeError),
    /// It is of another type.
    #[error("not a PNG, a JPEG, a GIF, a WebP or a PDF")]
    Type,
    /// An image too large.
    #[error("an image over the limit of 7.5 MB")]
    ImageSize,
    /// A PDF too large.
    #[error("a PDF over the limit of 20 MB")]
    PdfSize,
    /// An image with too many pixels.
    #[error(
        "{width} x {height} px, and the limit is {MOST_PIXELS} px a side: read a crop, or a copy \
         of at most {SCALED_TO} px a side"
    )]
    Pixels {
        /// Its width.
        width: usize,
        /// Its height.
        height: usize,
    },
    /// An image that does not say its size.
    #[error("a broken image: its size cannot be read")]
    Header(#[from] ImageError),
}

/// The type of the image or the PDF that `data` holds in base64.
///
/// # Errors
///
/// When the API would not take it.
pub fn media(data: &str) -> Result<&'static str, MediaError> {
    let bytes = STANDARD.decode(data)?;
    let mime = media_type(&bytes).ok_or(MediaError::Type)?;
    fits(mime, &bytes)?;
    Ok(mime)
}

/// Checks the sizes of `bytes`, of the type `mime`.
pub(crate) fn fits(mime: &str, bytes: &[u8]) -> Result<(), MediaError> {
    let over = |most| u64::try_from(bytes.len()).map_or(true, |length| length > most);
    if mime == PDF {
        return if over(MOST_PDF) {
            Err(MediaError::PdfSize)
        } else {
            Ok(())
        };
    }
    if over(MOST_IMAGE) {
        return Err(MediaError::ImageSize);
    }
    let size = imagesize::blob_size(bytes)?;
    if size.width == 0 || size.height == 0 {
        return Err(ImageError::CorruptedImage.into());
    }
    if size.width.max(size.height) > MOST_PIXELS {
        return Err(MediaError::Pixels {
            width: size.width,
            height: size.height,
        });
    }
    Ok(())
}

/// The type of an image or a PDF that starts with `head`.
pub(crate) fn media_type(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if head.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if head.starts_with(b"%PDF-") {
        Some(PDF)
    } else {
        None
    }
}
