//! Reading a PDF: what it is, how many pages, their text, its bookmarks,
//! and a page as a picture.
//!
//! Everything here works on the bytes alone, takes its time on the calling
//! thread (call it through `spawn_blocking`), and never fails the process:
//! a file that makes a reader give up comes back as [`Problem::Unreadable`].
//! A file is a PDF by how it begins, never by its name.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The most pages a document may have to be read at all.
pub const MAX_PAGES: usize = 2_000;
/// The most text kept of one document (characters over all pages).
const MAX_TEXT_CHARS: usize = 24 * 1024 * 1024;
/// The most text kept of one page; what lies beyond is cut.
const MAX_PAGE_CHARS: usize = 200_000;
/// How long reading one document may take.
const MOST_TIME: Duration = Duration::from_secs(90);
/// Bookmarks kept, and how deep.
const MAX_OUTLINE_ENTRIES: usize = 400;
const MAX_OUTLINE_DEPTH: u8 = 4;
/// A page counts as having text from this many letters or digits on.
const TEXT_PAGE_MIN_CHARS: usize = 16;
/// The longer side a page is drawn with, in pixels (see `tool_pictures`).
pub const PAGE_LONG_SIDE: f32 = 1568.0;

/// Why a file cannot be worked with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// Not a PDF, whatever it is called.
    NotPdf,
    /// It opens only with a password.
    Locked,
    /// It is damaged, or took too long to read.
    Unreadable,
    /// More pages than [`MAX_PAGES`].
    TooManyPages,
}

/// One bookmark: how deep it sits (1 is the top), what it says, and the
/// page it leads to (1 is the first), when that is known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineEntry {
    pub level: u8,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
}

/// A document once it is read.
#[derive(Debug, Clone)]
pub struct Read {
    /// The text of every page, in order. Empty for a page without a text
    /// layer (a scan, a page that is one picture).
    pub pages: Vec<String>,
    pub outline: Vec<OutlineEntry>,
}

impl Read {
    /// How many pages carry text that can be read and searched.
    pub fn text_pages(&self) -> usize {
        self.pages.iter().filter(|text| has_text(text)).count()
    }
}

/// Whether a page's text is more than a page number or a stray mark.
pub fn has_text(text: &str) -> bool {
    text.chars().filter(|c| c.is_alphanumeric()).count() >= TEXT_PAGE_MIN_CHARS
}

/// Whether these bytes are a PDF. The marker may sit a little into the
/// file (some programs write a few bytes first), as readers accept it.
pub fn is_pdf(data: &[u8]) -> bool {
    let head = &data[..data.len().min(1024)];
    head.windows(5).any(|window| window == b"%PDF-")
}

/// Read a document: its pages' text and its bookmarks.
pub fn read(data: Arc<Vec<u8>>) -> Result<Read, Problem> {
    if !is_pdf(&data) {
        return Err(Problem::NotPdf);
    }
    match catch_unwind(AssertUnwindSafe(|| read_inner(data))) {
        Ok(result) => result,
        Err(_) => Err(Problem::Unreadable),
    }
}

fn read_inner(data: Arc<Vec<u8>>) -> Result<Read, Problem> {
    let started = Instant::now();
    let document = pdf_oxide::PdfDocument::from_bytes(data).map_err(|_| Problem::Unreadable)?;
    // Many files are "encrypted" only to forbid printing or copying and
    // open without a password; those are read like any other.
    if document.is_encrypted() && !document.authenticate(b"").unwrap_or(false) {
        return Err(Problem::Locked);
    }
    let count = document.page_count().map_err(|_| Problem::Unreadable)?;
    if count == 0 {
        return Err(Problem::Unreadable);
    }
    if count > MAX_PAGES {
        return Err(Problem::TooManyPages);
    }

    let mut pages = Vec::with_capacity(count);
    let mut total = 0usize;
    let mut failed = 0usize;
    for index in 0..count {
        if started.elapsed() > MOST_TIME {
            return Err(Problem::Unreadable);
        }
        let text = match document.extract_text(index) {
            Ok(text) => tidy(&text),
            Err(_) => {
                failed += 1;
                String::new()
            }
        };
        total += text.len();
        if total > MAX_TEXT_CHARS {
            return Err(Problem::TooManyPages);
        }
        pages.push(text);
    }
    // A file whose pages cannot be reached at all is damaged; one with a
    // few bad pages is read as far as it goes.
    if failed == count {
        return Err(Problem::Unreadable);
    }

    let mut outline = Vec::new();
    if let Ok(Some(items)) = document.get_outline() {
        collect_outline(&items, 1, count, &mut outline);
    }
    Ok(Read { pages, outline })
}

fn collect_outline(
    items: &[pdf_oxide::outline::OutlineItem],
    level: u8,
    pages: usize,
    out: &mut Vec<OutlineEntry>,
) {
    for item in items {
        if out.len() >= MAX_OUTLINE_ENTRIES {
            return;
        }
        let title: String = item
            .title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(160)
            .collect();
        let page = match &item.dest {
            Some(pdf_oxide::outline::Destination::PageIndex(index)) if *index < pages => {
                Some(*index as u32 + 1)
            }
            _ => None,
        };
        if !title.is_empty() {
            out.push(OutlineEntry { level, title, page });
        }
        if level < MAX_OUTLINE_DEPTH {
            collect_outline(&item.children, level + 1, pages, out);
        }
    }
}

/// A page's text as it is kept: no control characters, no runs of empty
/// lines, lines without trailing blanks, of a bounded length.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_PAGE_CHARS));
    let mut empty_lines = 0usize;
    for line in text.lines() {
        let line: String = line
            .chars()
            .filter(|c| !c.is_control() || *c == '\t')
            .collect();
        let line = line.trim_end();
        if line.trim().is_empty() {
            empty_lines += 1;
            if empty_lines > 1 || out.is_empty() {
                continue;
            }
        } else {
            empty_lines = 0;
        }
        if out.len() + line.len() + 1 > MAX_PAGE_CHARS {
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim_end().to_string()
}

/// Draw one page (0 is the first) as a JPEG no larger than
/// [`PAGE_LONG_SIDE`] on its longer side.
pub fn render_page(data: &[u8], index: usize) -> Result<Vec<u8>, Problem> {
    if !is_pdf(data) {
        return Err(Problem::NotPdf);
    }
    match catch_unwind(AssertUnwindSafe(|| render_inner(data, index))) {
        Ok(result) => result,
        Err(_) => Err(Problem::Unreadable),
    }
}

fn render_inner(data: &[u8], index: usize) -> Result<Vec<u8>, Problem> {
    use hayro::hayro_syntax::LoadPdfError;
    use hayro::hayro_syntax::Pdf;

    let pdf = Pdf::new(data.to_vec()).map_err(|error| match error {
        LoadPdfError::Decryption(_) => Problem::Locked,
        LoadPdfError::Invalid => Problem::Unreadable,
    })?;
    let pages = pdf.pages();
    let page = pages.get(index).ok_or(Problem::Unreadable)?;
    let (width, height) = page.render_dimensions();
    if width < 1.0 || height < 1.0 {
        return Err(Problem::Unreadable);
    }
    // Drawn at about 150 dpi, and never larger than the model is shown.
    let scale = (PAGE_LONG_SIDE / width.max(height)).min(150.0 / 72.0);
    let pixmap = hayro::render(
        page,
        &hayro::RenderCache::new(),
        &hayro::hayro_interpret::InterpreterSettings::default(),
        &hayro::RenderSettings::default(),
        &hayro::PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: hayro::vello_cpu::color::palette::css::WHITE,
        },
    );
    let (width, height) = (pixmap.width() as u32, pixmap.height() as u32);
    // On white, so nothing is see-through: the colour is what is kept.
    let rgb: Vec<u8> = pixmap
        .data_as_u8_slice()
        .chunks_exact(4)
        .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
        .collect();
    let picture = image::RgbImage::from_raw(width, height, rgb).ok_or(Problem::Unreadable)?;
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 82)
        .encode_image(&picture)
        .map_err(|_| Problem::Unreadable)?;
    Ok(out)
}

/// PDFs made by hand, for the tests of everything that works with one.
#[cfg(test)]
pub(crate) mod fixtures {
    /// A PDF with one page per entry: `Some(text)` is a page of text lines,
    /// `None` a page that is only a picture (a scan has no text layer).
    pub fn pdf(pages: &[Option<String>]) -> Vec<u8> {
        pdf_with(pages, &[])
    }

    /// As [`pdf`], with bookmarks: a title and the page (1 is the first)
    /// each leads to.
    pub fn pdf_with(pages: &[Option<String>], bookmarks: &[(&str, usize)]) -> Vec<u8> {
        let count = pages.len();
        // 1 catalog, 2 pages, 3 font, 4 picture, then a page and its
        // content for every page, then the bookmarks.
        let page_object = |index: usize| 5 + 2 * index;
        let outline_root = 5 + 2 * count;
        let mut objects: Vec<Vec<u8>> = Vec::new();
        let outlines = if bookmarks.is_empty() {
            String::new()
        } else {
            format!(" /Outlines {outline_root} 0 R")
        };
        objects.push(format!("<< /Type /Catalog /Pages 2 0 R{outlines} >>").into_bytes());
        let kids: Vec<String> = (0..count)
            .map(|index| format!("{} 0 R", page_object(index)))
            .collect();
        objects.push(
            format!(
                "<< /Type /Pages /Kids [{}] /Count {count} >>",
                kids.join(" ")
            )
            .into_bytes(),
        );
        objects.push(
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        );
        let squares: Vec<u8> = (0..64u32)
            .map(|i| if (i / 8 + i % 8) % 2 == 0 { 30 } else { 220 })
            .collect();
        let mut picture = format!(
            "<< /Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray \
             /BitsPerComponent 8 /Length {} >>\nstream\n",
            squares.len()
        )
        .into_bytes();
        picture.extend_from_slice(&squares);
        picture.extend_from_slice(b"\nendstream");
        objects.push(picture);
        for (index, page) in pages.iter().enumerate() {
            objects.push(
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources \
                     << /Font << /F1 3 0 R >> /XObject << /Im1 4 0 R >> >> /Contents {} 0 R >>",
                    page_object(index) + 1
                )
                .into_bytes(),
            );
            let content = match page {
                Some(text) => {
                    let mut content = String::from("BT /F1 12 Tf 14 TL 60 780 Td\n");
                    for line in text.lines() {
                        let line = line
                            .replace('\\', "\\\\")
                            .replace('(', "\\(")
                            .replace(')', "\\)");
                        content.push_str(&format!("({line}) Tj T*\n"));
                    }
                    content.push_str("ET");
                    content
                }
                None => "q 400 0 0 400 100 300 cm /Im1 Do Q".to_string(),
            };
            objects.push(
                format!(
                    "<< /Length {} >>\nstream\n{content}\nendstream",
                    content.len()
                )
                .into_bytes(),
            );
        }
        if !bookmarks.is_empty() {
            let first = outline_root + 1;
            let last = outline_root + bookmarks.len();
            objects.push(
                format!(
                    "<< /Type /Outlines /First {first} 0 R /Last {last} 0 R /Count {} >>",
                    bookmarks.len()
                )
                .into_bytes(),
            );
            for (index, (title, page)) in bookmarks.iter().enumerate() {
                let own = first + index;
                let mut entry = format!(
                    "<< /Title ({title}) /Parent {outline_root} 0 R /Dest [{} 0 R /Fit]",
                    page_object(page - 1)
                );
                if index > 0 {
                    entry.push_str(&format!(" /Prev {} 0 R", own - 1));
                }
                if index + 1 < bookmarks.len() {
                    entry.push_str(&format!(" /Next {} 0 R", own + 1));
                }
                entry.push_str(" >>");
                objects.push(entry.into_bytes());
            }
        }

        let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offsets = Vec::with_capacity(objects.len());
        for (index, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
            out.extend_from_slice(object);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    /// A document of `count` pages of text, each naming its own number.
    pub fn long_pdf(count: usize) -> Vec<u8> {
        let pages: Vec<Option<String>> = (1..=count)
            .map(|number| {
                Some(format!(
                    "Chapter {number}\nThe quick brown fox number {number} jumps over the lazy dog.\n\
                     Reference code REF{number:04} belongs to this page only."
                ))
            })
            .collect();
        let bookmarks: Vec<(String, usize)> = (1..=count)
            .step_by(50)
            .map(|number| (format!("Part starting at chapter {number}"), number))
            .collect();
        let named: Vec<(&str, usize)> = bookmarks
            .iter()
            .map(|(title, page)| (title.as_str(), *page))
            .collect();
        pdf_with(&pages, &named)
    }

    /// The same document, saved so that it opens only with a password
    /// (`user` non-empty) or opens freely but is marked as protected
    /// (`user` empty: the lock many forms carry against copying).
    pub fn locked(plain: &[u8], user: &str) -> Vec<u8> {
        use pdf_oxide::editor::{DocumentEditor, EncryptionConfig, SaveOptions};
        let mut editor = DocumentEditor::from_bytes(plain.to_vec()).expect("open the fixture");
        let options = SaveOptions {
            encryption: Some(EncryptionConfig::new(user, "owner-secret")),
            ..SaveOptions::default()
        };
        editor
            .save_to_bytes_with_options(options)
            .expect("save the fixture with a lock")
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    fn text(lines: &str) -> Option<String> {
        Some(lines.to_string())
    }

    #[test]
    fn a_small_document_gives_its_pages_and_bookmarks() {
        let data = pdf_with(
            &[
                text("Rental agreement\nThe notice period is three months."),
                text("Signatures of both parties"),
            ],
            &[("Agreement", 1), ("Signatures", 2)],
        );
        let read = read(Arc::new(data)).unwrap();
        assert_eq!(read.pages.len(), 2);
        assert!(read.pages[0].contains("notice period is three months"));
        assert!(read.pages[1].contains("Signatures"));
        assert_eq!(read.text_pages(), 2);
        assert_eq!(
            read.outline,
            vec![
                OutlineEntry {
                    level: 1,
                    title: "Agreement".into(),
                    page: Some(1)
                },
                OutlineEntry {
                    level: 1,
                    title: "Signatures".into(),
                    page: Some(2)
                },
            ]
        );
    }

    #[test]
    fn a_document_of_hundreds_of_pages_is_read_whole() {
        let read = read(Arc::new(long_pdf(600))).unwrap();
        assert_eq!(read.pages.len(), 600);
        assert_eq!(read.text_pages(), 600);
        assert!(read.pages[0].contains("REF0001"));
        assert!(read.pages[599].contains("REF0600"));
        assert_eq!(read.outline.len(), 12);
        assert_eq!(read.outline[1].page, Some(51));
    }

    #[test]
    fn a_scan_has_pages_and_no_text() {
        let read = read(Arc::new(pdf(&[
            None,
            None,
            text("Only this page has words in it"),
        ])))
        .unwrap();
        assert_eq!(read.pages.len(), 3);
        assert_eq!(read.text_pages(), 1);
        assert!(read.pages[0].is_empty());
    }

    #[test]
    fn a_password_lock_is_told_from_a_lock_against_copying() {
        let plain = pdf(&[text("Private matters of the household")]);
        assert_eq!(
            read(Arc::new(locked(&plain, "secret"))).unwrap_err(),
            Problem::Locked
        );
        // Protected, and opens without a password: read like any other.
        let open = read(Arc::new(locked(&plain, ""))).unwrap();
        assert!(open.pages[0].contains("Private matters"));
    }

    #[test]
    fn what_is_not_a_pdf_is_not_read_whatever_it_is_called() {
        for data in [
            &b"PK\x03\x04 a zip archive renamed to .pdf"[..],
            b"<html><body>%PDF</body></html>",
            b"",
            &[0xff, 0xd8, 0xff, 0xe0][..],
        ] {
            assert!(!is_pdf(data));
            assert_eq!(read(Arc::new(data.to_vec())).unwrap_err(), Problem::NotPdf);
        }
        // Begins like one and is none: damaged, not a crash.
        assert_eq!(
            read(Arc::new(
                b"%PDF-1.7\nnothing that follows is a document".to_vec()
            ))
            .unwrap_err(),
            Problem::Unreadable
        );
    }

    #[test]
    fn too_many_pages_are_refused() {
        let pages: Vec<Option<String>> = (0..MAX_PAGES + 1).map(|_| text("x")).collect();
        assert_eq!(
            read(Arc::new(pdf(&pages))).unwrap_err(),
            Problem::TooManyPages
        );
    }

    #[test]
    fn a_page_is_drawn_as_a_picture_of_a_sane_size() {
        let data = pdf(&[text("A page to look at"), None]);
        for index in 0..2 {
            let jpeg = render_page(&data, index).unwrap();
            assert_eq!(
                image::guess_format(&jpeg).unwrap(),
                image::ImageFormat::Jpeg
            );
            let picture = image::load_from_memory(&jpeg).unwrap();
            assert!(picture.width().max(picture.height()) <= PAGE_LONG_SIDE as u32);
            assert!(picture.width() > 400);
        }
        // The scan's page is not white all over: the picture is drawn.
        let scan = image::load_from_memory(&render_page(&data, 1).unwrap())
            .unwrap()
            .to_luma8();
        assert!(scan.pixels().any(|pixel| pixel[0] < 100));
        assert_eq!(render_page(&data, 2).unwrap_err(), Problem::Unreadable);
        assert_eq!(render_page(b"not a pdf", 0).unwrap_err(), Problem::NotPdf);
        assert_eq!(
            render_page(&locked(&data, "secret"), 0).unwrap_err(),
            Problem::Locked
        );
    }

    #[test]
    fn page_text_is_kept_tidy() {
        assert_eq!(tidy("a  \n\n\n\nb\u{0}\n"), "a\n\nb");
        assert!(!has_text("  12 "));
        assert!(has_text("Seventeen letters in all"));
    }
}
