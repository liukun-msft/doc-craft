use crate::error::{DocError, Result};
use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};
use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn write_zip_entries(entries: &[(&str, &str)]) -> Result<Vec<u8>> {
    let mut buf = Cursor::new(Vec::new());
    let mut writer = ZipWriter::new(&mut buf);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, content) in entries {
        writer.start_file(*name, opts)?;
        writer.write_all(content.as_bytes())?;
    }
    writer.finish()?;
    Ok(buf.into_inner())
}

/// Build a valid OOXML DOCX containing:
/// - Heading1 -> Heading3 (optional heading jump for lint tests)
/// - Deliberately split `<w:r>` runs: `{{` + `client_name` + `}}` with bold `<w:rPr>` on first run
/// - A 2-row table with an optional empty cell
/// - Header & Footer parts
pub fn build_sample_docx(with_defects: bool) -> Result<Vec<u8>> {
    let second_heading_style = if with_defects { "Heading3" } else { "Heading2" };
    let empty_cell_text = if with_defects { "" } else { "$480,000" };
    let tbd_para = if with_defects {
        r#"<w:p><w:r><w:t>Delivery timeline: [TBD] pending legal sign-off.</w:t></w:r></w:p>"#
    } else {
        r#"<w:p><w:r><w:t>Delivery timeline: Q3 2026 confirmed.</w:t></w:r></w:p>"#
    };

    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Enterprise Proposal</w:t></w:r></w:p>
    <w:p>
      <w:r><w:t xml:space="preserve">Prepared for </w:t></w:r>
      <w:r><w:rPr><w:b/><w:color w:val="1F4E79"/></w:rPr><w:t>{{{{</w:t></w:r>
      <w:r><w:t>client_name</w:t></w:r>
      <w:r><w:t>}}}}</w:t></w:r>
      <w:r><w:t xml:space="preserve"> — Confidential.</w:t></w:r>
    </w:p>
    <w:p><w:pPr><w:pStyle w:val="{second_heading_style}"/></w:pPr><w:r><w:t>Pricing Summary</w:t></w:r></w:p>
    {tbd_para}
    <w:tbl>
      <w:tr>
        <w:tc><w:p><w:r><w:t>Tier</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>Annual Fee</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:p><w:r><w:t>Enterprise</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>{empty_cell_text}</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
  </w:body>
</w:document>"#
    );

    let header_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>Proposal for {{client_name}}</w:t></w:r></w:p>
</w:hdr>"#;

    let footer_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>doc-craft generated sample</w:t></w:r></w:p>
</w:ftr>"#;

    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/>
  <Override PartName="/word/footer1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"/>
</Types>"#;

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer" Target="footer1.xml"/>
</Relationships>"#;

    write_zip_entries(&[
        ("[Content_Types].xml", content_types),
        ("_rels/.rels", root_rels),
        ("word/document.xml", &doc_xml),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/header1.xml", header_xml),
        ("word/footer1.xml", footer_xml),
    ])
}

/// Build a valid multi-sheet OOXML XLSX fixture:
/// - Sheet `Revenue`: quarterly revenue & cost rows + Margin formulas.
/// - Sheet `Summary`: cross-sheet `SUM(Revenue!B2:B5)` and `AVERAGE(Revenue!D2:D5)`.
///
/// When `with_defects = true`:
/// - Row 4 (`Revenue!B4`) is `0`, making `D4 = (B4-C4)/B4` evaluate to `#DIV/0!`
/// - Row 5 (`Revenue!D5`) has a hardcoded number instead of a formula (formula inconsistency)
/// - `Summary!B2` has a stale cached value `99999` (cached-vs-computed drift)
///
/// When `with_cycle = true`: adds a `Cycle` sheet with `A1=B1+1`, `B1=A1+1`.
pub fn build_sample_xlsx(with_defects: bool, with_cycle: bool) -> Result<Vec<u8>> {
    let q3_rev = if with_defects { "0" } else { "160" };
    let q3_d4_cached = if with_defects {
        r#"<c r="D4" t="e"><f>(B4-C4)/B4</f><v>#DIV/0!</v></c>"#
    } else {
        r#"<c r="D4"><f>(B4-C4)/B4</f><v>0.375</v></c>"#
    };
    let q4_d5_cell = if with_defects {
        // Hardcoded number inside a formula column!
        r#"<c r="D5"><v>0.4</v></c>"#
    } else {
        r#"<c r="D5"><f>(B5-C5)/B5</f><v>0.4</v></c>"#
    };

    let sheet1 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1">
      <c r="A1" t="inlineStr"><is><t>Quarter</t></is></c>
      <c r="B1" t="inlineStr"><is><t>Revenue</t></is></c>
      <c r="C1" t="inlineStr"><is><t>Cost</t></is></c>
      <c r="D1" t="inlineStr"><is><t>Margin</t></is></c>
    </row>
    <row r="2">
      <c r="A2" t="inlineStr"><is><t>Q1</t></is></c>
      <c r="B2"><v>100</v></c>
      <c r="C2"><v>60</v></c>
      <c r="D2"><f>(B2-C2)/B2</f><v>0.4</v></c>
    </row>
    <row r="3">
      <c r="A3" t="inlineStr"><is><t>Q2</t></is></c>
      <c r="B3"><v>120</v></c>
      <c r="C3"><v>72</v></c>
      <c r="D3"><f>(B3-C3)/B3</f><v>0.4</v></c>
    </row>
    <row r="4">
      <c r="A4" t="inlineStr"><is><t>Q3</t></is></c>
      <c r="B4"><v>{q3_rev}</v></c>
      <c r="C4"><v>100</v></c>
      {q3_d4_cached}
    </row>
    <row r="5">
      <c r="A5" t="inlineStr"><is><t>Q4</t></is></c>
      <c r="B5"><v>200</v></c>
      <c r="C5"><v>120</v></c>
      {q4_d5_cell}
    </row>
  </sheetData>
</worksheet>"#
    );

    let total_cached = if with_defects { "99999" } else { "580" };
    let sheet2 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1">
      <c r="A1" t="inlineStr"><is><t>Metric</t></is></c>
      <c r="B1" t="inlineStr"><is><t>Value</t></is></c>
    </row>
    <row r="2">
      <c r="A2" t="inlineStr"><is><t>Total Revenue</t></is></c>
      <c r="B2"><f>SUM(Revenue!B2:B5)</f><v>{total_cached}</v></c>
    </row>
    <row r="3">
      <c r="A3" t="inlineStr"><is><t>Total Cost</t></is></c>
      <c r="B3"><f>SUM(Revenue!C2:C5)</f><v>352</v></c>
    </row>
    <row r="4">
      <c r="A4" t="inlineStr"><is><t>Gross Profit</t></is></c>
      <c r="B4"><f>B2-B3</f><v>228</v></c>
    </row>
  </sheetData>
</worksheet>"#
    );

    let cycle_sheet = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1">
      <c r="A1"><f>B1+1</f><v>0</v></c>
      <c r="B1"><f>A1+1</f><v>0</v></c>
    </row>
  </sheetData>
</worksheet>"#;

    let extra_sheet_tag = if with_cycle {
        r#"<sheet name="Cycle" sheetId="3" r:id="rId3"/>"#
    } else {
        ""
    };
    let extra_rel = if with_cycle {
        r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet3.xml"/>"#
    } else {
        ""
    };
    let extra_ct = if with_cycle {
        r#"<Override PartName="/xl/worksheets/sheet3.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#
    } else {
        ""
    };

    let workbook_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="Revenue" sheetId="1" r:id="rId1"/>
    <sheet name="Summary" sheetId="2" r:id="rId2"/>
    {extra_sheet_tag}
  </sheets>
</workbook>"#
    );

    let wb_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
  {extra_rel}
</Relationships>"#
    );

    let content_types = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  {extra_ct}
</Types>"#
    );

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#;

    let mut entries: Vec<(&str, &str)> = vec![
        ("[Content_Types].xml", &content_types),
        ("_rels/.rels", root_rels),
        ("xl/workbook.xml", &workbook_xml),
        ("xl/_rels/workbook.xml.rels", &wb_rels),
        ("xl/worksheets/sheet1.xml", &sheet1),
        ("xl/worksheets/sheet2.xml", &sheet2),
    ];
    if with_cycle {
        entries.push(("xl/worksheets/sheet3.xml", cycle_sheet));
    }
    write_zip_entries(&entries)
}

/// Build a valid 2-slide OOXML PPTX fixture with EMU coordinates, a table, and speaker notes.
/// When `with_defects = true`:
/// - Slide 1 has an overflowing text box (long paragraph inside a small 28pt box)
/// - Slide 2 has two overlapping non-background shapes + an empty placeholder
pub fn build_sample_pptx(with_defects: bool) -> Result<Vec<u8>> {
    let body_text = if with_defects {
        "This executive summary intentionally overflows the compact text box geometry because an AI agent pasted six dense lines of financial commentary, regional breakdowns, margin drivers, risk mitigation notes, and compliance caveats into a small 28pt callout card without checking EMU bounds."
    } else {
        "Q4 revenue reached $580M (+24% YoY) with 39.3% gross margin."
    };

    let slide1 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <p:cSld>
    <p:spTree>
      <p:sp>
        <p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>
        <p:spPr><a:xfrm><a:off x="457200" y="274638"/><a:ext cx="11277600" cy="900000"/></a:xfrm></p:spPr>
        <p:txBody><a:bodyPr/><a:p><a:r><a:rPr sz="3200"/><a:t>Q4 Board Review — {{{{company}}}}</a:t></a:r></a:p></p:txBody>
      </p:sp>
      <p:sp>
        <p:nvSpPr><p:cNvPr id="3" name="Summary Box"/><p:cNvSpPr/><p:nvPr><p:ph type="body"/></p:nvPr></p:nvSpPr>
        <p:spPr><a:xfrm><a:off x="457200" y="1500000"/><a:ext cx="4000000" cy="900000"/></a:xfrm></p:spPr>
        <p:txBody><a:bodyPr/><a:p><a:r><a:rPr sz="2800"/><a:t>{body_text}</a:t></a:r></a:p></p:txBody>
      </p:sp>
    </p:spTree>
  </p:cSld>
</p:sld>"#
    );

    let card2_x = if with_defects { "2000000" } else { "6200000" };
    let extra_empty_ph = if with_defects {
        r#"<p:sp>
        <p:nvSpPr><p:cNvPr id="6" name="Empty Subtitle"/><p:cNvSpPr/><p:nvPr><p:ph type="subTitle"/></p:nvPr></p:nvSpPr>
        <p:spPr><a:xfrm><a:off x="457200" y="5500000"/><a:ext cx="4000000" cy="500000"/></a:xfrm></p:spPr>
        <p:txBody><a:bodyPr/><a:p><a:r><a:t></a:t></a:r></a:p></p:txBody>
      </p:sp>"#
    } else {
        ""
    };

    let slide2 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <p:cSld>
    <p:spTree>
      <p:sp>
        <p:nvSpPr><p:cNvPr id="2" name="Title 2"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>
        <p:spPr><a:xfrm><a:off x="457200" y="274638"/><a:ext cx="11277600" cy="900000"/></a:xfrm></p:spPr>
        <p:txBody><a:bodyPr/><a:p><a:r><a:rPr sz="3000"/><a:t>Regional Performance</a:t></a:r></a:p></p:txBody>
      </p:sp>
      <p:sp>
        <p:nvSpPr><p:cNvPr id="4" name="Left KPI Card"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
        <p:spPr><a:xfrm><a:off x="500000" y="1600000"/><a:ext cx="4500000" cy="2200000"/></a:xfrm></p:spPr>
        <p:txBody><a:bodyPr/><a:p><a:r><a:rPr sz="1800"/><a:t>North America: $320M</a:t></a:r></a:p></p:txBody>
      </p:sp>
      <p:sp>
        <p:nvSpPr><p:cNvPr id="5" name="Right KPI Card"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
        <p:spPr><a:xfrm><a:off x="{card2_x}" y="1800000"/><a:ext cx="4500000" cy="2200000"/></a:xfrm></p:spPr>
        <p:txBody><a:bodyPr/><a:p><a:r><a:rPr sz="1800"/><a:t>EMEA + APAC: $260M</a:t></a:r></a:p></p:txBody>
      </p:sp>
      {extra_empty_ph}
    </p:spTree>
  </p:cSld>
</p:sld>"#
    );

    let notes1 = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:notes xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <p:cSld><p:spTree><p:sp>
    <p:nvSpPr><p:cNvPr id="2" name="Notes"/><p:cNvSpPr/><p:nvPr><p:ph type="body"/></p:nvPr></p:nvSpPr>
    <p:txBody><a:bodyPr/><a:p><a:r><a:t>Emphasize margin recovery in Q4 for {{company}}.</a:t></a:r></a:p></p:txBody>
  </p:sp></p:spTree></p:cSld>
</p:notes>"#;

    let pres_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:sldIdLst>
    <p:sldId id="256" r:id="rId1"/>
    <p:sldId id="257" r:id="rId2"/>
  </p:sldIdLst>
  <p:sldSz cx="12192000" cy="6858000"/>
</p:presentation>"#;

    let pres_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide2.xml"/>
</Relationships>"#;

    let slide1_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide1.xml"/>
</Relationships>"#;

    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>
  <Override PartName="/ppt/slides/slide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>
  <Override PartName="/ppt/slides/slide2.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>
  <Override PartName="/ppt/notesSlides/notesSlide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.notesSlide+xml"/>
</Types>"#;

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>
</Relationships>"#;

    write_zip_entries(&[
        ("[Content_Types].xml", content_types),
        ("_rels/.rels", root_rels),
        ("ppt/presentation.xml", pres_xml),
        ("ppt/_rels/presentation.xml.rels", pres_rels),
        ("ppt/slides/slide1.xml", &slide1),
        ("ppt/slides/_rels/slide1.xml.rels", slide1_rels),
        ("ppt/slides/slide2.xml", &slide2),
        ("ppt/notesSlides/notesSlide1.xml", notes1),
    ])
}

/// Build a valid multi-page PDF via `lopdf` with real text pages and optional blank/image-only page.
pub fn build_sample_pdf(page_texts: &[&str], title: &str) -> Result<Vec<u8>> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();

    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => font_id,
        },
    });

    let mut kids = Vec::new();
    for text in page_texts {
        let mut ops = Vec::new();
        if !text.is_empty() {
            ops.push(Operation::new("BT", vec![]));
            ops.push(Operation::new("Tf", vec!["F1".into(), 12.into()]));
            ops.push(Operation::new("Td", vec![72.into(), 720.into()]));
            for (li, line) in text.lines().enumerate() {
                if li > 0 {
                    ops.push(Operation::new("Td", vec![0.into(), (-18).into()]));
                }
                ops.push(Operation::new("Tj", vec![Object::string_literal(line)]));
            }
            ops.push(Operation::new("ET", vec![]));
        }
        let content = Content { operations: ops };
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            content.encode().map_err(|e| DocError::Pdf(e.to_string()))?,
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        kids.push(Object::Reference(page_id));
    }

    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => page_texts.len() as i64,
        }),
    );

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    let info_id = doc.add_object(dictionary! {
        "Title" => Object::string_literal(title),
        "Author" => Object::string_literal("doc-craft"),
        "Producer" => Object::string_literal("doc-craft pure-Rust engine"),
    });
    doc.trailer.set("Root", catalog_id);
    doc.trailer.set("Info", info_id);

    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|e| DocError::Pdf(e.to_string()))?;
    Ok(out)
}
