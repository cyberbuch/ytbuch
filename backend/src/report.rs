//! Пакет report: един HTML5 документ към PDF и офис документи.
//! PDF минава през ironpress; DOCX и ODT се генерират тук върху zip 9
//! (ferrodoc държеше zip 8 с уязвимости и нямаше по-нова версия).
//! Шрифтът DejaVu е вграден в бинаря, за да няма зависимости от системата.

use std::io::{Cursor, Read, Write};

use axum::http::StatusCode;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::{api_err, ApiError};

const FONT: &[u8] = include_bytes!("../data/DejaVuSans.ttf");
const FONT_NAME: &str = "DejaVu";

const STYLE: &str = r#"
@page { size: A4; margin: 18mm 14mm; }
body { font-family: DejaVu, sans-serif; font-size: 10pt; color: #17211c; }
h1 { font-size: 15pt; text-align: center; margin: 0 0 6pt; }
p { margin: 0 0 3pt; }
p.gap { height: 6pt; }
table { width: 100%; border-collapse: collapse; margin: 0 0 8pt; }
th, td { border: 1px solid #999; padding: 3pt 5pt; text-align: left; vertical-align: top; }
th { background: #eef6f2; font-weight: bold; }
table.totals { width: 60%; margin-left: auto; }
table.totals td { border: none; border-top: 1px solid #999; }
table.totals td+td { text-align: right; }
"#;

pub enum Block {
    Head(String),
    Line(String),
    Table(Vec<Vec<String>>),
    /// Таблица „етикет — сума“. Сумата е вдясно, до края на листа.
    Totals(Vec<Vec<String>>),
}

pub fn html(blocks: &[Block]) -> String {
    let mut body = String::new();
    for block in blocks {
        match block {
            Block::Head(t) => body.push_str(&format!("<h1>{}</h1>", esc(t))),
            Block::Line(t) if t.is_empty() => body.push_str("<p class=\"gap\"></p>"),
            Block::Line(t) => body.push_str(&format!("<p>{}</p>", esc(t))),
            Block::Table(rows) => body.push_str(&table(rows)),
            Block::Totals(rows) => body.push_str(&totals(rows)),
        }
    }
    format!(
        "<!doctype html><html lang=\"bg\"><head><meta charset=\"utf-8\">\
         <style>{STYLE}</style></head><body>{body}</body></html>"
    )
}

pub fn pdf(blocks: &[Block]) -> Result<Vec<u8>, ApiError> {
    ironpress::HtmlConverter::new()
        .add_font(FONT_NAME, FONT.to_vec())
        .sanitize(false)
        .convert(&html(blocks))
        .map_err(|e| api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

pub fn office(blocks: &[Block], format: &str) -> Result<Vec<u8>, ApiError> {
    match format {
        "docx" => docx(blocks),
        "odt" => {
            let bytes = odt(blocks)?;
            odt_align_totals(bytes, &totals_tables(blocks))
        }
        _ => Err(api_err(StatusCode::UNPROCESSABLE_ENTITY, "format трябва да е docx или odt")),
    }
}

fn zip_err(e: impl std::fmt::Display) -> ApiError {
    api_err(StatusCode::INTERNAL_SERVER_ERROR, format!("office: {e}"))
}

fn write_zip(entries: &[(&str, Vec<u8>, bool)]) -> Result<Vec<u8>, ApiError> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data, stored) in entries {
        let method = if *stored { CompressionMethod::Stored } else { CompressionMethod::Deflated };
        writer
            .start_file(*name, SimpleFileOptions::default().compression_method(method))
            .map_err(zip_err)?;
        writer.write_all(data).map_err(zip_err)?;
    }
    Ok(writer.finish().map_err(zip_err)?.into_inner())
}

/// DOCX: минимален OOXML пакет — document.xml + styles + rels.
fn docx(blocks: &[Block]) -> Result<Vec<u8>, ApiError> {
    let mut body = String::new();
    for block in blocks {
        match block {
            Block::Head(t) => body.push_str(&format!(
                "<w:p><w:pPr><w:jc w:val=\"center\"/><w:spacing w:after=\"120\"/></w:pPr>\
                 <w:r><w:rPr><w:b/><w:sz w:val=\"30\"/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                esc(t)
            )),
            Block::Line(t) if t.is_empty() => body.push_str("<w:p><w:pPr><w:spacing w:after=\"120\"/></w:pPr></w:p>"),
            Block::Line(t) => body.push_str(&format!(
                "<w:p><w:pPr><w:spacing w:after=\"60\"/></w:pPr><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                esc(t)
            )),
            Block::Table(rows) => body.push_str(&docx_table(rows, false)),
            Block::Totals(rows) => body.push_str(&docx_table(rows, true)),
        }
    }
    let document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
         <w:body>{body}\
         <w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/>\
         <w:pgMar w:top=\"1020\" w:right=\"794\" w:bottom=\"1020\" w:left=\"794\"/></w:sectPr>\
         </w:body></w:document>"
    );
    let styles = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <w:styles xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
         <w:docDefaults><w:rPrDefault><w:rPr>\
         <w:rFonts w:ascii=\"DejaVu Sans\" w:hAnsi=\"DejaVu Sans\"/><w:sz w:val=\"20\"/>\
         </w:rPr></w:rPrDefault></w:docDefaults>\
         <w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/></w:style>\
         </w:styles>";
    let content_types = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
         <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
         <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
         <Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\
         <Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/>\
         </Types>";
    let rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
         <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>\
         </Relationships>";
    let doc_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
         <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>\
         </Relationships>";
    write_zip(&[
        ("[Content_Types].xml", content_types.as_bytes().to_vec(), false),
        ("_rels/.rels", rels.as_bytes().to_vec(), false),
        ("word/document.xml", document.into_bytes(), false),
        ("word/styles.xml", styles.as_bytes().to_vec(), false),
        ("word/_rels/document.xml.rels", doc_rels.as_bytes().to_vec(), false),
    ])
}

fn docx_table(rows: &[Vec<String>], totals: bool) -> String {
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let borders = if totals {
        "<w:tblBorders><w:top w:val=\"single\" w:sz=\"4\" w:color=\"999999\"/></w:tblBorders>"
    } else {
        "<w:tblBorders>\
         <w:top w:val=\"single\" w:sz=\"4\" w:color=\"999999\"/><w:left w:val=\"single\" w:sz=\"4\" w:color=\"999999\"/>\
         <w:bottom w:val=\"single\" w:sz=\"4\" w:color=\"999999\"/><w:right w:val=\"single\" w:sz=\"4\" w:color=\"999999\"/>\
         <w:insideH w:val=\"single\" w:sz=\"4\" w:color=\"999999\"/><w:insideV w:val=\"single\" w:sz=\"4\" w:color=\"999999\"/>\
         </w:tblBorders>"
    };
    let width = if totals { "3000" } else { "5000" };
    let jc = if totals { "<w:jc w:val=\"right\"/>" } else { "" };
    let mut out = format!(
        "<w:tbl><w:tblPr><w:tblW w:w=\"{width}\" w:type=\"pct\"/>{jc}{borders}</w:tblPr><w:tblGrid>"
    );
    for _ in 0..cols {
        out.push_str("<w:gridCol/>");
    }
    out.push_str("</w:tblGrid>");
    for (i, row) in rows.iter().enumerate() {
        out.push_str("<w:tr>");
        for (j, cell) in row.iter().enumerate() {
            let header = !totals && i == 0;
            let shade = if header { "<w:shd w:val=\"clear\" w:fill=\"EEF6F2\"/>" } else { "" };
            let bold = if header || totals { "<w:b/>" } else { "" };
            let align = if totals && j + 1 == row.len() { "<w:jc w:val=\"right\"/>" } else { "" };
            out.push_str(&format!(
                "<w:tc><w:tcPr>{shade}</w:tcPr><w:p><w:pPr>{align}</w:pPr>\
                 <w:r><w:rPr>{bold}</w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p></w:tc>",
                esc(cell)
            ));
        }
        out.push_str("</w:tr>");
    }
    out.push_str("</w:tbl>");
    out
}

/// ODT: mimetype (stored) + manifest + content.xml + styles.xml.
fn odt(blocks: &[Block]) -> Result<Vec<u8>, ApiError> {
    let mut body = String::new();
    for block in blocks {
        match block {
            Block::Head(t) => body.push_str(&format!("<text:p text:style-name=\"H1\">{}</text:p>", esc(t))),
            Block::Line(t) if t.is_empty() => body.push_str("<text:p text:style-name=\"P1\"/>"),
            Block::Line(t) => body.push_str(&format!("<text:p text:style-name=\"P1\">{}</text:p>", esc(t))),
            Block::Table(rows) => body.push_str(&odt_table(rows, false)),
            Block::Totals(rows) => body.push_str(&odt_table(rows, true)),
        }
    }
    let content = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <office:document-content \
         xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" \
         xmlns:style=\"urn:oasis:names:tc:opendocument:xmlns:style:1.0\" \
         xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" \
         xmlns:table=\"urn:oasis:names:tc:opendocument:xmlns:table:1.0\" \
         xmlns:fo=\"urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0\" \
         office:version=\"1.2\">\
         <office:automatic-styles>\
         <style:style style:name=\"T1\" style:family=\"table\"><style:table-properties style:width=\"17cm\" table:border-model=\"collapsing\"/></style:style>\
         <style:style style:name=\"T2\" style:family=\"table\"><style:table-properties style:width=\"10.2cm\" fo:margin-left=\"auto\" fo:margin-right=\"0cm\"/></style:style>\
         <style:style style:name=\"C1\" style:family=\"table-cell\"><style:table-cell-properties fo:border=\"0.02cm solid #999999\" fo:padding=\"0.1cm\"/></style:style>\
         <style:style style:name=\"CH\" style:family=\"table-cell\"><style:table-cell-properties fo:border=\"0.02cm solid #999999\" fo:padding=\"0.1cm\" fo:background-color=\"#eef6f2\"/></style:style>\
         <style:style style:name=\"CT\" style:family=\"table-cell\"><style:table-cell-properties fo:border-top=\"0.02cm solid #999999\" fo:padding=\"0.1cm\"/></style:style>\
         <style:style style:name=\"{RIGHT_STYLE}\" style:family=\"table-cell\" style:parent-style-name=\"CT\"><style:table-cell-properties fo:text-align=\"end\"/></style:style>\
         <style:style style:name=\"B1\" style:family=\"text\"><style:text-properties fo:font-weight=\"bold\"/></style:style>\
         <style:style style:name=\"P1\" style:family=\"paragraph\"><style:paragraph-properties fo:margin-bottom=\"0.1cm\"/></style:style>\
         <style:style style:name=\"H1\" style:family=\"paragraph\"><style:paragraph-properties fo:text-align=\"center\" fo:margin-bottom=\"0.2cm\"/><style:text-properties fo:font-size=\"15pt\" fo:font-weight=\"bold\"/></style:style>\
         </office:automatic-styles>\
         <office:body><office:text>{body}</office:text></office:body></office:document-content>"
    );
    let styles = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <office:document-styles \
         xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" \
         xmlns:style=\"urn:oasis:names:tc:opendocument:xmlns:style:1.0\" \
         xmlns:fo=\"urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0\" \
         office:version=\"1.2\">\
         <office:styles><style:default-style style:family=\"paragraph\">\
         <style:text-properties style:font-name=\"DejaVu Sans\" fo:font-size=\"10pt\"/>\
         </style:default-style></office:styles></office:document-styles>";
    let manifest = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\" manifest:version=\"1.2\">\
         <manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"application/vnd.oasis.opendocument.text\"/>\
         <manifest:file-entry manifest:full-path=\"content.xml\" manifest:media-type=\"text/xml\"/>\
         <manifest:file-entry manifest:full-path=\"styles.xml\" manifest:media-type=\"text/xml\"/>\
         </manifest:manifest>";
    write_zip(&[
        ("mimetype", b"application/vnd.oasis.opendocument.text".to_vec(), true),
        ("META-INF/manifest.xml", manifest.as_bytes().to_vec(), false),
        ("content.xml", content.into_bytes(), false),
        ("styles.xml", styles.as_bytes().to_vec(), false),
    ])
}

fn odt_table(rows: &[Vec<String>], totals: bool) -> String {
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let tstyle = if totals { "T2" } else { "T1" };
    let mut out = format!("<table:table table:style-name=\"{tstyle}\"><table:table-column table:number-columns-repeated=\"{cols}\"/>");
    for (i, row) in rows.iter().enumerate() {
        out.push_str("<table:table-row>");
        for (j, cell) in row.iter().enumerate() {
            // Последната клетка на тоталите остава без style-name —
            // odt_align_totals добавя TotalsRight (наследява CT).
            let cstyle = if totals {
                if j + 1 == row.len() { "" } else { " table:style-name=\"CT\"" }
            } else if i == 0 {
                " table:style-name=\"CH\""
            } else {
                " table:style-name=\"C1\""
            };
            let bold = if (!totals && i == 0) || totals { "<text:span text:style-name=\"B1\">" } else { "" };
            let bold_end = if bold.is_empty() { "" } else { "</text:span>" };
            out.push_str(&format!(
                "<table:table-cell{cstyle} office:value-type=\"string\"><text:p>{bold}{}{bold_end}</text:p></table:table-cell>",
                esc(cell)
            ));
        }
        out.push_str("</table:table-row>");
    }
    out.push_str("</table:table>");
    out
}

/// PDF от таблица с редове. За справки от дневника.
pub fn grid_pdf(grid: &[Vec<String>]) -> Result<Vec<u8>, ApiError> {
    pdf(&[Block::Table(grid.to_vec())])
}

fn table(rows: &[Vec<String>]) -> String {
    let mut out = String::from("<table>");
    for (i, row) in rows.iter().enumerate() {
        out.push_str("<tr>");
        let tag = if i == 0 { "th" } else { "td" };
        for cell in row {
            out.push_str(&format!("<{tag}>{}</{tag}>", esc(cell)));
        }
        out.push_str("</tr>");
    }
    out.push_str("</table>");
    out
}

fn totals(rows: &[Vec<String>]) -> String {
    let mut out = String::from("<table class=\"totals\">");
    for row in rows {
        out.push_str("<tr>");
        for (i, cell) in row.iter().enumerate() {
            if i + 1 == row.len() {
                out.push_str(&format!("<td align=\"right\">{}</td>", esc(cell)));
            } else {
                out.push_str(&format!("<td>{}</td>", esc(cell)));
            }
        }
        out.push_str("</tr>");
    }
    out.push_str("</table>");
    out
}

fn esc(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if c.is_control() && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

/// Поредни номера на тоталите сред таблиците в документа.
fn totals_tables(blocks: &[Block]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut n = 0;
    for block in blocks {
        match block {
            Block::Table(_) => n += 1,
            Block::Totals(_) => {
                out.push(n);
                n += 1;
            }
            _ => {}
        }
    }
    out
}

const RIGHT_STYLE: &str = "TotalsRight";

/// ferrodoc-odt не записва подравняване на клетките (widths and alignments
/// are dropped), затова то се добавя в content.xml след генерацията.
fn odt_align_totals(bytes: Vec<u8>, tables: &[usize]) -> Result<Vec<u8>, ApiError> {
    if tables.is_empty() {
        return Ok(bytes);
    }
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(odt_err)?;
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(odt_err)?;
        let name = file.name().map_err(odt_err)?.to_string();
        let mut data = Vec::new();
        file.read_to_end(&mut data).map_err(odt_err)?;
        entries.push((name, data));
    }
    for (name, data) in entries.iter_mut() {
        if name == "content.xml" {
            let xml = String::from_utf8_lossy(data).into_owned();
            *data = align_right_cells(&xml, tables).into_bytes();
        }
    }
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in &entries {
        let method = if name.as_str() == "mimetype" {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        writer
            .start_file(name.as_str(), SimpleFileOptions::default().compression_method(method))
            .map_err(odt_err)?;
        writer.write_all(data).map_err(odt_err)?;
    }
    Ok(writer.finish().map_err(odt_err)?.into_inner())
}

fn odt_err(e: impl std::fmt::Display) -> ApiError {
    api_err(StatusCode::INTERNAL_SERVER_ERROR, format!("odt: {e}"))
}

/// Последната клетка на всеки ред в избраните таблици става дясно подравнена.
fn align_right_cells(xml: &str, tables: &[usize]) -> String {
    let mut inserts: Vec<(usize, String)> = Vec::new();
    for (index, (start, end)) in table_spans(xml).into_iter().enumerate() {
        if !tables.contains(&index) {
            continue;
        }
        for (row_start, row_end) in spans_within(xml, start, end, "<table:table-row", "</table:table-row>") {
            if let Some(pos) = last_tag(xml, row_start, row_end, "<table:table-cell") {
                inserts.push((
                    pos + "<table:table-cell".len(),
                    format!(" table:style-name=\"{RIGHT_STYLE}\""),
                ));
            }
        }
    }
    if inserts.is_empty() {
        return xml.to_string();
    }
    let style = format!(
        "<style:style style:name=\"{RIGHT_STYLE}\" style:family=\"table-cell\">\
         <style:paragraph-properties fo:text-align=\"end\"/></style:style>"
    );
    if !xml.contains(&format!("style:name=\"{RIGHT_STYLE}\"")) {
        if let Some(pos) = xml.find("<office:automatic-styles>") {
            inserts.push((pos + "<office:automatic-styles>".len(), style));
        }
    }
    inserts.sort_by_key(|(pos, _)| *pos);
    let mut out = String::with_capacity(xml.len() + inserts.len() * 128);
    let mut last = 0;
    for (pos, text) in inserts {
        out.push_str(&xml[last..pos]);
        out.push_str(&text);
        last = pos;
    }
    out.push_str(&xml[last..]);
    out
}

/// Граници на таблици `table:table` в документа.
fn table_spans(xml: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(start) = find_tag(xml, pos, xml.len(), "<table:table") {
        let Some(close) = xml[start..].find("</table:table>") else {
            break;
        };
        let end = start + close + "</table:table>".len();
        out.push((start, end));
        pos = end;
    }
    out
}

/// Граници на `open...close` в диапазона [from, to).
fn spans_within(xml: &str, from: usize, to: usize, open: &str, close: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut pos = from;
    while let Some(start) = find_tag(xml, pos, to, open) {
        let Some(rel) = xml[start..to].find(close) else {
            break;
        };
        let end = start + rel;
        out.push((start, end));
        pos = end + close.len();
    }
    out
}

fn last_tag(xml: &str, from: usize, to: usize, tag: &str) -> Option<usize> {
    let mut pos = from;
    let mut last = None;
    while let Some(start) = find_tag(xml, pos, to, tag) {
        last = Some(start);
        pos = start + tag.len();
    }
    last
}

/// Позиция на отварящ таг; `tag` да не е префикс на по-дълъг елемент.
fn find_tag(xml: &str, from: usize, to: usize, tag: &str) -> Option<usize> {
    let mut pos = from;
    while let Some(rel) = xml[pos..to].find(tag) {
        let at = pos + rel;
        let after = at + tag.len();
        match xml.as_bytes().get(after) {
            Some(b' ') | Some(b'>') | Some(b'/') => return Some(at),
            _ => pos = after,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<Block> {
        vec![
            Block::Head("ФАКТУРА".into()),
            Block::Line("№ 0000000001".into()),
            Block::Table(vec![
                vec!["No".into(), "Стока".into()],
                vec!["1".into(), "Консултация <с&д>".into()],
            ]),
        ]
    }

    #[test]
    fn html_is_html5_and_escapes() {
        let h = html(&sample());
        assert!(h.starts_with("<!doctype html>"));
        assert!(h.contains("ФАКТУРА"));
        assert!(h.contains("Консултация &lt;с&amp;д&gt;"));
        assert!(h.contains("<table>"));
    }

    #[test]
    fn totals_are_right_aligned() {
        let blocks = vec![Block::Totals(vec![
            vec!["Данъчна основа".into(), "250.00 EUR".into()],
            vec!["ОБЩО ЗА ПЛАЩАНЕ".into(), "300.00 EUR".into()],
        ])];
        let h = html(&blocks);
        assert!(h.contains("<table class=\"totals\">"));
        assert!(h.contains("<td align=\"right\">300.00 EUR</td>"));
    }

    #[test]
    fn office_packages_are_valid() {
        let blocks = vec![
            Block::Head("Заглавие".into()),
            Block::Line("ред".into()),
            Block::Table(vec![vec!["а".into(), "1".into()], vec!["б".into(), "2".into()]]),
            Block::Totals(vec![vec!["Общо".into(), "3.00".into()]]),
        ];
        let d = office(&blocks, "docx").expect("docx");
        let o = office(&blocks, "odt").expect("odt");
        std::fs::write("/tmp/ytbuch-sample.docx", &d).unwrap();
        std::fs::write("/tmp/ytbuch-sample.odt", &o).unwrap();
        let mut az = ZipArchive::new(Cursor::new(d)).unwrap();
        let names: Vec<String> = (0..az.len()).map(|i| az.by_index(i).unwrap().name().unwrap().to_string()).collect();
        assert!(names.contains(&"word/document.xml".to_string()));
        assert!(names.contains(&"[Content_Types].xml".to_string()));
        let mut oz = ZipArchive::new(Cursor::new(o)).unwrap();
        {
            let m = oz.by_index(0).unwrap();
            assert_eq!(m.name().unwrap(), "mimetype");
            assert_eq!(m.compression(), CompressionMethod::Stored);
        }
        let mut content = String::new();
        oz.by_name("content.xml").unwrap().read_to_string(&mut content).unwrap();
        assert_eq!(content.matches("style:name=\"TotalsRight\"").count(), 1);
        assert!(content.contains("table:style-name=\"TotalsRight\""));
    }

    #[test]
    fn pdf_totals() {
        let blocks = vec![Block::Head("Тест".into()), Block::Table(vec![vec!["а".into(), "1".into()]]), Block::Totals(vec![vec!["Общо".into(), "1.00".into()]])];
        let pdf = pdf(&blocks).expect("pdf totals");
        assert!(pdf.starts_with(b"%PDF"));
    }

    #[test]
    fn pdf_is_pdf() {
        let pdf = pdf(&sample()).expect("pdf");
        assert!(pdf.starts_with(b"%PDF"));
        assert!(pdf.windows(5).any(|w| w == b"%%EOF"));
    }

    #[test]
    fn office_files_are_archives() {
        let docx = office(&sample(), "docx").expect("docx");
        let odt = office(&sample(), "odt").expect("odt");
        assert_eq!(&docx[..2], b"PK");
        assert_eq!(&odt[..2], b"PK");
        assert!(docx.windows(12).any(|w| w == b"word/document") || docx.windows(10).any(|w| w == b"[Content_T"));
        assert!(odt.windows(8).any(|w| w == b"mimetype"));
    }

    #[test]
    fn odt_totals_are_right_aligned() {
        let blocks = vec![
            Block::Table(vec![vec!["No".into(), "Стока".into()]]),
            Block::Totals(vec![
                vec!["Данъчна основа".into(), "250.00 EUR".into()],
                vec!["ОБЩО ЗА ПЛАЩАНЕ".into(), "300.00 EUR".into()],
            ]),
        ];
        let bytes = office(&blocks, "odt").expect("odt");
        let mut archive = ZipArchive::new(Cursor::new(&bytes)).expect("zip");
        let mut data = Vec::new();
        archive
            .by_name("content.xml")
            .expect("content.xml")
            .read_to_end(&mut data)
            .expect("read");
        let xml = String::from_utf8_lossy(&data);
        assert!(xml.contains("fo:text-align=\"end\""));
        assert!(xml.contains(&format!("table:style-name=\"{RIGHT_STYLE}\"")));
    }
}
