// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `read`: whole lines of a file, exactly, or an image or a PDF. The lines the model has already
//! seen can be left out.

use std::{
    fs::{self, File},
    io::{self, Read as _},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    str::{self, Utf8Error},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use imagesize::{ImageError, ImageSize};
use similar::{Algorithm, DiffOp, capture_diff_slices};

use crate::{
    shown::{File as Known, Shown},
    status::{Skip, Status},
};

/// The most bytes of lines one call gives.
const MOST_SHOWN: usize = 16 * 1024;
/// The fewest lines that are left out together.
const LEAST_SKIPPED: usize = 5;
/// The largest text file that is read.
pub(crate) const MOST_TEXT: u64 = 64 * 1024 * 1024;
/// The largest image: 10 MB in base64, the most the API takes.
const MOST_IMAGE: u64 = 7_500_000;
/// The most pixels of a side of an image. The API takes 8000, but not when a request has more than
/// 20 images, those of earlier turns included. An entry is never changed, so an image over the
/// lower limit would block the session once there are that many.
const MOST_PIXELS: usize = 3000;
/// The side to which Claude scales down a larger image.
const SCALED_TO: usize = 2576;
/// The largest PDF.
const MOST_PDF: u64 = 20_000_000;
/// The number of bytes that tell the type of a file.
const HEAD: u64 = 12;
/// The type of a PDF.
const PDF: &str = "application/pdf";

/// What a file holds.
#[derive(Debug, PartialEq, Eq)]
pub enum Contents {
    /// Lines of text. `status` says which.
    Text {
        /// Such as `lines 1-310 of 900, continue at offset 311`.
        status: String,
        /// The lines, exactly as in the file, and one line for each range the status says was
        /// left out.
        text: String,
    },
    /// An image or a PDF.
    Media {
        /// Its type.
        mime: &'static str,
        /// Its bytes, in base64.
        data: String,
    },
}

/// Why a file was not read.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// The system refused.
    #[error("cannot read {}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The path names a directory.
    #[error("{} is a directory: list it with nu", path.display())]
    Directory {
        /// The directory.
        path: PathBuf,
    },
    /// The path names something like a FIFO or a device.
    #[error("{} is not a regular file", path.display())]
    Special {
        /// The path.
        path: PathBuf,
    },
    /// A text file too large to read.
    #[error("{} is a text file over 64 MiB: read it with nu", path.display())]
    TextSize {
        /// The file.
        path: PathBuf,
    },
    /// An image too large for the API.
    #[error("{} is an image over the limit of 7.5 MB", path.display())]
    ImageSize {
        /// The file.
        path: PathBuf,
    },
    /// An image with too many pixels for the API.
    #[error(
        "{} is {width} x {height} px, and the limit is {MOST_PIXELS} px a side: read a crop, or a \
         copy of at most {SCALED_TO} px a side",
        path.display()
    )]
    ImagePixels {
        /// The file.
        path: PathBuf,
        /// Its width.
        width: usize,
        /// Its height.
        height: usize,
    },
    /// An image that does not say its size, which the API would refuse.
    #[error("{} is a broken image: its size cannot be read", path.display())]
    ImageHeader {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: ImageError,
    },
    /// A PDF too large for the API.
    #[error("{} is a PDF over the limit of 20 MB", path.display())]
    PdfSize {
        /// The file.
        path: PathBuf,
    },
    /// Lines were asked of a file that has none.
    #[error("`offset` and `limit` are for text, and {} is an image or a PDF", path.display())]
    Range {
        /// The file.
        path: PathBuf,
    },
    /// The file is neither text nor media.
    #[error("{} is not UTF-8 text: read it with nu", path.display())]
    NotText {
        /// The file.
        path: PathBuf,
        /// Where it stops being text.
        #[source]
        source: Utf8Error,
    },
    /// The first line asked for is not there.
    #[error("offset {offset} is past the end: the file has {lines} lines")]
    PastEnd {
        /// The first line asked for.
        offset: usize,
        /// The number of lines of the file.
        lines: usize,
    },
    /// The first line asked for does not fit.
    #[error("line {line} is over 16 KiB: read it with nu")]
    LongLine {
        /// Its number.
        line: usize,
    },
}

/// Reads at most `limit` lines of the file at `path` from line `offset`, both from 1, and gives at
/// most 16 KiB. An image or a PDF is read whole, and takes neither.
///
/// Runs of at least 5 lines that are in `shown` are left out when that makes the reply shorter,
/// unless the last `read` asked for the same and left lines out.
///
/// # Errors
///
/// When the file cannot be read, is too large or is not what was asked for.
pub fn read(
    path: &Path,
    offset: Option<NonZeroUsize>,
    limit: Option<NonZeroUsize>,
    shown: Option<&Shown>,
) -> Result<Contents, ReadError> {
    let known = shown
        .and_then(|shown| shown.file(path))
        .filter(|file| file.repeat != Some((offset, limit)));
    of(path, offset, limit, known)
}

/// [`read`], leaving out what is in `known`.
pub(crate) fn of(
    path: &Path,
    offset: Option<NonZeroUsize>,
    limit: Option<NonZeroUsize>,
    known: Option<&Known>,
) -> Result<Contents, ReadError> {
    let failed = |source| ReadError::Io {
        path: path.to_owned(),
        source,
    };
    // Looked at before it is opened: opening a FIFO waits for someone to write to it.
    let metadata = fs::metadata(path).map_err(failed)?;
    if metadata.is_dir() {
        return Err(ReadError::Directory {
            path: path.to_owned(),
        });
    }
    if !metadata.is_file() {
        return Err(ReadError::Special {
            path: path.to_owned(),
        });
    }
    let mut file = File::open(path).map_err(failed)?;
    let mut bytes: Vec<u8> = Vec::new();
    (&mut file)
        .take(HEAD)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    let media = media_type(&bytes);
    let most = match media {
        Some(PDF) => MOST_PDF,
        Some(_) => MOST_IMAGE,
        None => MOST_TEXT,
    };
    // Enough to see that a file is over `most`, and no more.
    file.take(most).read_to_end(&mut bytes).map_err(failed)?;
    if u64::try_from(bytes.len()).map_or(true, |length| length > most) {
        let path = path.to_owned();
        return Err(match media {
            Some(PDF) => ReadError::PdfSize { path },
            Some(_) => ReadError::ImageSize { path },
            None => ReadError::TextSize { path },
        });
    }
    if let Some(mime) = media {
        if offset.is_some() || limit.is_some() {
            return Err(ReadError::Range {
                path: path.to_owned(),
            });
        }
        if mime != PDF {
            let size = dimensions(&bytes).map_err(|source| ReadError::ImageHeader {
                path: path.to_owned(),
                source,
            })?;
            if size.width.max(size.height) > MOST_PIXELS {
                return Err(ReadError::ImagePixels {
                    path: path.to_owned(),
                    width: size.width,
                    height: size.height,
                });
            }
        }
        return Ok(Contents::Media {
            mime,
            data: STANDARD.encode(bytes),
        });
    }
    let text = str::from_utf8(&bytes).map_err(|source| ReadError::NotText {
        path: path.to_owned(),
        source,
    })?;
    lines(
        text,
        offset.map_or(1, NonZeroUsize::get),
        limit.map_or(usize::MAX, NonZeroUsize::get),
        known,
    )
}

/// The size of an image, of which no side is 0.
fn dimensions(bytes: &[u8]) -> Result<ImageSize, ImageError> {
    let size = imagesize::blob_size(bytes)?;
    if size.width == 0 || size.height == 0 {
        return Err(ImageError::CorruptedImage);
    }
    Ok(size)
}

/// The type of an image or a PDF that starts with `head`.
fn media_type(head: &[u8]) -> Option<&'static str> {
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

fn reply(status: &Status, text: String) -> Contents {
    Contents::Text {
        status: status.to_string(),
        text,
    }
}

/// At most `limit` lines of `text` from line `offset`, which is at least 1.
fn lines(
    text: &str,
    offset: usize,
    limit: usize,
    known: Option<&Known>,
) -> Result<Contents, ReadError> {
    let total = text.split_inclusive('\n').count();
    if total == 0 && offset == 1 {
        return Ok(reply(&Status::empty(), String::new()));
    }
    if offset > total {
        return Err(ReadError::PastEnd {
            offset,
            lines: total,
        });
    }
    let asked = text.split_inclusive('\n').skip(offset - 1).take(limit);
    if let Some(known) = known
        && let Some(shorter) = skipping(asked.clone(), offset, total, known)
    {
        return Ok(shorter);
    }
    let mut shown = String::new();
    let mut last = offset - 1;
    for line in asked {
        if shown.len() + line.len() > MOST_SHOWN {
            break;
        }
        shown.push_str(line);
        last += 1;
    }
    if last < offset {
        return Err(ReadError::LongLine { line: offset });
    }
    let status = Status {
        first: offset,
        last,
        total,
        skipped: Vec::new(),
    };
    Ok(reply(&status, shown))
}

/// The reply that leaves out what is `known` of the lines `asked`, the first of which is line
/// `offset`. `None` when that is not shorter than sending the same lines.
fn skipping<'a>(
    asked: impl Iterator<Item = &'a str>,
    offset: usize,
    total: usize,
    known: &Known,
) -> Option<Contents> {
    let asked: Vec<&str> = candidates(asked, known);
    let mut skips = already(known, &asked, offset).into_iter().peekable();
    let mut status = Status {
        first: offset,
        last: offset - 1,
        total,
        skipped: Vec::new(),
    };
    let mut sent = String::new();
    // What sending all of the lines of the reply would take.
    let mut whole = 0;
    let mut rest = asked.as_slice();
    while let Some(&line) = rest.first() {
        let skip = skips.next_if(|skip| skip.first == status.last + 1);
        let count = skip.map_or(1, |skip| skip.lines);
        let (covered, after) = rest.split_at_checked(count)?;
        let piece: String = match skip {
            Some(skip) => {
                // It ends as the last line it stands for.
                let end = if covered.last()?.ends_with('\n') {
                    "\n"
                } else {
                    ""
                };
                skip.placeholder() + end
            }
            None => line.to_owned(),
        };
        if sent.len() + piece.len() > MOST_SHOWN {
            break;
        }
        sent.push_str(&piece);
        whole += covered.iter().map(|line| line.len()).sum::<usize>();
        status.last += count;
        status.skipped.extend(skip);
        rest = after;
    }
    if status.skipped.is_empty() {
        return None;
    }
    let plain = Status {
        skipped: Vec::new(),
        ..status
    };
    let shorter = status.to_string().len() + sent.len() < plain.to_string().len() + whole;
    shorter.then(|| reply(&status, sent))
}

/// The first lines of `asked`, as many as a reply can cover: what it does not send is `known`.
/// Bounds the work on a large file.
pub(crate) fn candidates<'a>(asked: impl Iterator<Item = &'a str>, known: &Known) -> Vec<&'a str> {
    let room = known.lines().map(str::len).sum::<usize>() + MOST_SHOWN;
    let mut bytes = 0;
    asked
        .take_while(|line| {
            bytes += line.len();
            bytes <= room
        })
        .collect()
}

/// The runs of at least 5 lines of `asked`, which starts at line `offset`, that are `known`.
fn already(known: &Known, asked: &[&str], offset: usize) -> Vec<Skip> {
    let (places, old): (Vec<(usize, usize)>, Vec<&str>) = known
        .quotable()
        .map(|(run, number, line)| ((run, number), line))
        .unzip();
    let mut skips: Vec<Skip> = Vec::new();
    for op in capture_diff_slices(Algorithm::Myers, &old, asked) {
        let DiffOp::Equal {
            old_index,
            new_index,
            len,
        } = op
        else {
            continue;
        };
        let Some(equal) = places.get(old_index..old_index + len) else {
            continue;
        };
        let mut first = offset + new_index;
        // Split where two runs meet, or a line that cannot be left out is between.
        for part in equal.chunk_by(|a, b| a.0 == b.0 && a.1 + 1 == b.1) {
            if part.len() >= LEAST_SKIPPED
                && let Some(&(_, at)) = part.first()
            {
                skips.push(Skip {
                    first,
                    lines: part.len(),
                    at,
                });
            }
            first += part.len();
        }
    }
    skips
}
