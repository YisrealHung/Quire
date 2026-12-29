use flate2::Compression;
use flate2::write::ZlibEncoder;
use quire_engine::{
    DiagnosticCategory, ObjRef, PdfDocument, PdfObject, PdfStream, RenderOptions, RenderWorker,
    XRefKind, build_sample_pdf, filters::decode_stream, lexer::Lexer, parser::parse_object,
    render_page,
};
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::Arc;

fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

fn build_minimal_pdf(media_box: &str, content: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut offsets = vec![0usize];
    out.extend_from_slice(b"%PDF-1.4\n");

    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    offsets.push(out.len());
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox {media_box} /Contents 4 0 R >>\nendobj\n"
        )
        .as_bytes(),
    );

    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{content}\nendstream\nendobj\n",
            content.len()
        )
        .as_bytes(),
    );

    let xref_off = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for &off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    out
}

#[test]
fn lexer_and_parser_basics() {
    // Nested literal string with escapes
    let mut lex = Lexer::new(b"(hello (nested) \\n \\050world\\051)");
    assert_eq!(
        parse_object(&mut lex).unwrap(),
        PdfObject::String(b"hello (nested) \n (world)".to_vec())
    );

    // Hex string with whitespace and odd nibble padding
    let mut lex = Lexer::new(b"<48 69 4>");
    assert_eq!(
        parse_object(&mut lex).unwrap(),
        PdfObject::String(vec![0x48, 0x69, 0x40])
    );

    // Name with #XX hex escape
    let mut lex = Lexer::new(b"/A#20B#2fC");
    assert_eq!(
        parse_object(&mut lex).unwrap(),
        PdfObject::Name("A B/C".to_string())
    );

    // Indirect reference vs plain integers
    let mut lex = Lexer::new(b"[12 0 R 42 7]");
    assert_eq!(
        parse_object(&mut lex).unwrap(),
        PdfObject::Array(vec![
            PdfObject::Reference(ObjRef {
                num: 12,
                generation: 0
            }),
            PdfObject::Integer(42),
            PdfObject::Integer(7),
        ])
    );

    // Stream with direct /Length
    let mut lex = Lexer::new(b"<< /Length 5 >>\nstream\nabcde\nendstream");
    let obj = parse_object(&mut lex).unwrap();
    let stream = obj.as_stream().unwrap();
    assert_eq!(stream.data, b"abcde");

    // Stream with indirect /Length (fallback scans to endstream)
    let mut lex = Lexer::new(b"<< /Length 99 0 R >>\nstream\nxyz\r\nendstream");
    let obj = parse_object(&mut lex).unwrap();
    let stream = obj.as_stream().unwrap();
    assert_eq!(stream.data, b"xyz");
}

#[test]
fn filters_flate_png_predictors_ascii() {
    // Plain FlateDecode
    let mut dict = BTreeMap::new();
    dict.insert("Filter".to_string(), PdfObject::Name("FlateDecode".into()));
    let s = PdfStream {
        dict,
        data: zlib_compress(b"Quire pure rust"),
    };
    assert_eq!(decode_stream(&s).unwrap(), b"Quire pure rust");

    // FlateDecode with PNG Predictor: row 0 = Up (0,2,4,6), row 1 = Sub (1,1,1,1), row 2 = Paeth
    let mut raw = Vec::new();
    // Row 0: filter Up (2), prev is zeros -> [10, 20, 30, 40]
    raw.extend_from_slice(&[2, 10, 20, 30, 40]);
    // Row 1: filter Sub (1), bpp=1 -> [5, 5+3=8, 8+2=10, 10+1=11]
    raw.extend_from_slice(&[1, 5, 3, 2, 1]);
    // Row 2: filter Paeth (4), bpp=1 -> reconstructed from prev=[10,20,30,40]? No, prev is row 1 [5,8,10,11]
    // col 0: a=0, b=5, c=0 => paeth=5; val=1 => 6
    // col 1: a=6, b=8, c=5 => p=9, pa=3, pb=1, pc=4 => paeth=8; val=2 => 10
    // col 2: a=10, b=10, c=8 => p=12, pa=2, pb=2, pc=4 => paeth=10; val=3 => 13
    // col 3: a=13, b=11, c=10 => p=14, pa=1, pb=3, pc=4 => paeth=13; val=4 => 17
    raw.extend_from_slice(&[4, 1, 2, 3, 4]);

    let mut parms = BTreeMap::new();
    parms.insert("Predictor".to_string(), PdfObject::Integer(12));
    parms.insert("Columns".to_string(), PdfObject::Integer(4));
    let mut dict = BTreeMap::new();
    dict.insert("Filter".to_string(), PdfObject::Name("FlateDecode".into()));
    dict.insert("DecodeParms".to_string(), PdfObject::Dictionary(parms));
    let s = PdfStream {
        dict,
        data: zlib_compress(&raw),
    };
    assert_eq!(
        decode_stream(&s).unwrap(),
        vec![10, 20, 30, 40, 5, 8, 10, 11, 6, 10, 13, 17]
    );

    // ASCIIHexDecode
    let mut dict = BTreeMap::new();
    dict.insert(
        "Filter".to_string(),
        PdfObject::Name("ASCIIHexDecode".into()),
    );
    let s = PdfStream {
        dict,
        data: b"41 42 43 4>".to_vec(),
    };
    assert_eq!(decode_stream(&s).unwrap(), vec![0x41, 0x42, 0x43, 0x40]);

    // ASCII85Decode (including 'z' shorthand and ~>)
    let mut dict = BTreeMap::new();
    dict.insert(
        "Filter".to_string(),
        PdfObject::Name("ASCII85Decode".into()),
    );
    let s = PdfStream {
        dict,
        data: b"87cURD]j7BEbo80 z ~>".to_vec(),
    };
    assert_eq!(
        decode_stream(&s).unwrap(),
        b"Hello world!\0\0\0\0".to_vec()
    );
}

#[test]
fn xref_prev_incremental_update() {
    let mut out = build_minimal_pdf("[0 0 100 100]", "1 0 0 rg 0 0 100 100 re f");
    let prev_xref = {
        let s = String::from_utf8_lossy(&out);
        let idx = s.rfind("startxref").unwrap();
        s[idx + 9..]
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<usize>()
            .unwrap()
    };

    // Incremental update overrides object 4 with a blue square
    let new_content = "0 0 1 rg 0 0 100 100 re f";
    let obj4_off = out.len();
    out.extend_from_slice(
        format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{new_content}\nendstream\nendobj\n",
            new_content.len()
        )
        .as_bytes(),
    );
    let xref2_off = out.len();
    out.extend_from_slice(
        format!(
            "xref\n4 1\n{obj4_off:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R /Prev {prev_xref} >>\nstartxref\n{xref2_off}\n%%EOF\n"
        )
        .as_bytes(),
    );

    let doc = PdfDocument::from_bytes(out).unwrap();
    let page = render_page(
        &doc,
        0,
        &RenderOptions {
            dpi: 72.0,
            ..RenderOptions::default()
        },
    )
    .unwrap();
    let px = page.pixel_rgba(50, 50).unwrap();
    assert_eq!(px, [0, 0, 255, 255], "incremental update should make page blue");
}

#[test]
fn xref_stream_and_objstm_loading() {
    // Build a PDF 1.5 where Catalog (1), Pages (2), and Page (3) live inside ObjStm (4),
    // and the cross-reference is stored as an XRef Stream (5).
    let o1 = b"<< /Type /Catalog /Pages 2 0 R >>";
    let o2 = b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>";
    let o3 = b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 80 60] /Contents 6 0 R >>";

    let mut stm_body = Vec::new();
    let off1 = 0;
    let off2 = off1 + o1.len() + 1;
    let off3 = off2 + o2.len() + 1;
    let header = format!("1 {off1} 2 {off2} 3 {off3} ");
    let first = header.len();
    stm_body.extend_from_slice(header.as_bytes());
    stm_body.extend_from_slice(o1);
    stm_body.push(b' ');
    stm_body.extend_from_slice(o2);
    stm_body.push(b' ');
    stm_body.extend_from_slice(o3);
    let stm_compressed = zlib_compress(&stm_body);

    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.5\n");

    let off_objstm = out.len();
    out.extend_from_slice(
        format!(
            "4 0 obj\n<< /Type /ObjStm /N 3 /First {first} /Filter /FlateDecode /Length {} >>\nstream\n",
            stm_compressed.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&stm_compressed);
    out.extend_from_slice(b"\nendstream\nendobj\n");

    let content = b"0 1 0 rg 0 0 80 60 re f";
    let off_content = out.len();
    out.extend_from_slice(
        format!(
            "6 0 obj\n<< /Length {} >>\nstream\n",
            content.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(content);
    out.extend_from_slice(b"\nendstream\nendobj\n");

    let off_xref = out.len();
    // /W [1 2 1] => 4 bytes per entry for objects 0..=6
    let mut xref_raw = Vec::new();
    let push_entry = |buf: &mut Vec<u8>, t: u8, f2: u16, f3: u8| {
        buf.push(t);
        buf.extend_from_slice(&f2.to_be_bytes());
        buf.push(f3);
    };
    push_entry(&mut xref_raw, 0, 0, 255); // 0: free
    push_entry(&mut xref_raw, 2, 4, 0); // 1: compressed in ObjStm 4, index 0
    push_entry(&mut xref_raw, 2, 4, 1); // 2: compressed in ObjStm 4, index 1
    push_entry(&mut xref_raw, 2, 4, 2); // 3: compressed in ObjStm 4, index 2
    push_entry(&mut xref_raw, 1, off_objstm as u16, 0); // 4: ObjStm
    push_entry(&mut xref_raw, 1, off_xref as u16, 0); // 5: XRef stream
    push_entry(&mut xref_raw, 1, off_content as u16, 0); // 6: content stream

    let xref_compressed = zlib_compress(&xref_raw);
    out.extend_from_slice(
        format!(
            "5 0 obj\n<< /Type /XRef /Size 7 /Root 1 0 R /W [1 2 1] /Filter /FlateDecode /Length {} >>\nstream\n",
            xref_compressed.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&xref_compressed);
    out.extend_from_slice(b"\nendstream\nendobj\n");
    out.extend_from_slice(format!("startxref\n{off_xref}\n%%EOF\n").as_bytes());

    let doc = PdfDocument::from_bytes(out).unwrap();
    assert_eq!(doc.xref_kind(), XRefKind::Stream);
    assert_eq!(doc.page_count(), 1);
    let page = render_page(
        &doc,
        0,
        &RenderOptions {
            dpi: 72.0,
            ..RenderOptions::default()
        },
    )
    .unwrap();
    assert_eq!((page.width, page.height), (80, 60));
    assert_eq!(page.pixel_rgba(40, 30), Some([0, 255, 0, 255]));
}

#[test]
fn coordinate_system_and_cm_transform() {
    let content = "\
1 0 0 rg 0 0 40 40 re f
0 0 1 rg 60 60 40 40 re f
q
  1 0 0 1 50 0 cm
  0 1 0 rg 0 40 20 20 re f
Q
0.5 0.5 0.5 rg 0 40 20 20 re f
";
    let pdf = build_minimal_pdf("[0 0 100 100]", content);
    let doc = PdfDocument::from_bytes(pdf).unwrap();
    let page = render_page(
        &doc,
        0,
        &RenderOptions {
            dpi: 72.0,
            ..RenderOptions::default()
        },
    )
    .unwrap();

    assert_eq!((page.width, page.height), (100, 100));
    // PDF (20, 20) bottom-left -> image (20, 80) is red
    assert_eq!(page.pixel_rgba(20, 80), Some([255, 0, 0, 255]));
    // PDF (80, 80) top-right -> image (80, 20) is blue
    assert_eq!(page.pixel_rgba(80, 20), Some([0, 0, 255, 255]));
    // Translated green square: PDF (50..70, 40..60) -> image (60, 50)
    assert_eq!(page.pixel_rgba(60, 50), Some([0, 255, 0, 255]));
    // After Q restores CTM, gray square sits at PDF (0..20, 40..60) -> image (10, 50)
    let gray = page.pixel_rgba(10, 50).unwrap();
    assert!((gray[0] as i32 - 128).abs() <= 1);
    assert!((gray[1] as i32 - 128).abs() <= 1);
    assert!((gray[2] as i32 - 128).abs() <= 1);
}

#[test]
fn sample_pdf_renders_text_and_vectors() {
    let bytes = build_sample_pdf();
    let doc = PdfDocument::from_bytes(bytes).unwrap();
    assert_eq!(doc.xref_kind(), XRefKind::Table);
    assert_eq!(doc.page_count(), 1);

    let page = render_page(&doc, 0, &RenderOptions::default()).unwrap();
    let png = page.encode_png().unwrap();
    assert!(png.starts_with(b"\x89PNG"), "output should be a valid PNG");
    assert_eq!(
        page.diagnostics.executed_ops, page.diagnostics.total_ops,
        "all sample PDF ops should execute after Phase 3"
    );
    assert!(
        page.diagnostics.unsupported_counts.is_empty(),
        "unexpected unsupported features: {:?}",
        page.diagnostics.unsupported_counts
    );

    // Check that dark text pixels exist in the "Hello Quire" region (PDF x:50..200, y:245..270 at 150 DPI)
    let scale = 150.0 / 72.0;
    let x0 = (50.0 * scale) as u32;
    let x1 = (190.0 * scale) as u32;
    let y0 = ((300.0 - 270.0) * scale) as u32;
    let y1 = ((300.0 - 245.0) * scale) as u32;
    let mut dark_pixels = 0usize;
    for y in y0..y1 {
        for x in x0..x1 {
            if let Some([r, g, b, _]) = page.pixel_rgba(x, y)
                && r < 80
                && g < 80
                && b < 80
            {
                dark_pixels += 1;
            }
        }
    }
    assert!(
        dark_pixels > 50,
        "expected rendered text pixels in 'Hello Quire' region, got {dark_pixels}"
    );
}

#[test]
fn graceful_degradation_logs_unknown_operators() {
    let content = "1 0 0 rg 10 10 30 30 re f ZZUNKNOWN 1 2 FOOBAR";
    let pdf = build_minimal_pdf("[0 0 100 100]", content);
    let doc = PdfDocument::from_bytes(pdf).unwrap();
    let page = render_page(&doc, 0, &RenderOptions::default()).unwrap();
    assert!(
        page.diagnostics
            .unsupported_counts
            .contains_key(&(DiagnosticCategory::Operator, "ZZUNKNOWN".to_string()))
    );
    assert!(
        page.diagnostics
            .unsupported_counts
            .contains_key(&(DiagnosticCategory::Operator, "FOOBAR".to_string()))
    );
}

#[test]
fn tounicode_cmap_and_winansi_differences() {
    use quire_engine::{SingleByteEncoding, ToUnicodeMap};

    let cmap = b"
begincmap
2 beginbfchar
<0003> <0041>
<0004> <0042>
endbfchar
2 beginbfrange
<0010> <0012> <0030>
<0020> <0021> [<0058> <0059>]
endbfrange
endcmap";
    let parsed = ToUnicodeMap::parse(cmap);
    assert_eq!(parsed.lookup(0x0003), Some("A"));
    assert_eq!(parsed.lookup(0x0004), Some("B"));
    assert_eq!(parsed.lookup(0x0010), Some("0"));
    assert_eq!(parsed.lookup(0x0011), Some("1"));
    assert_eq!(parsed.lookup(0x0012), Some("2"));
    assert_eq!(parsed.lookup(0x0020), Some("X"));
    assert_eq!(parsed.lookup(0x0021), Some("Y"));

    let win = SingleByteEncoding::win_ansi();
    assert_eq!(win.code_to_char(0x80), Some('\u{20AC}')); // Euro
    assert_eq!(win.code_to_char(0x93), Some('\u{201C}')); // Left double quote

    let mut enc_dict = BTreeMap::new();
    enc_dict.insert(
        "BaseEncoding".to_string(),
        PdfObject::Name("WinAnsiEncoding".to_string()),
    );
    enc_dict.insert(
        "Differences".to_string(),
        PdfObject::Array(vec![
            PdfObject::Integer(0x01),
            PdfObject::Name("fi".to_string()),
            PdfObject::Name("emdash".to_string()),
        ]),
    );
    let doc = PdfDocument::from_bytes(build_sample_pdf()).unwrap();
    let enc = SingleByteEncoding::from_pdf_encoding(&doc, Some(&PdfObject::Dictionary(enc_dict)));
    assert_eq!(enc.code_to_char(0x01), Some('\u{FB01}'));
    assert_eq!(enc.code_to_char(0x02), Some('\u{2014}'));
}

#[test]
fn filters_lzw_and_run_length() {
    use quire_engine::filters::{decode_lzw, decode_run_length};

    // RunLengthDecode: literal "AB" (len=1), repeat 'C' 4 times (257-4=253), EOD (128)
    let rl_data = [1u8, b'A', b'B', 253, b'C', 128];
    assert_eq!(decode_run_length(&rl_data).unwrap(), b"ABCCCC");

    // LZWDecode with clear code (256), 'A' (65), 'B' (66), 'A' (65), EOD (257) in 9-bit MSB
    let codes: [u16; 5] = [256, 65, 66, 65, 257];
    let mut bit_buf = 0u32;
    let mut bit_count = 0u32;
    let mut lzw_bytes = Vec::new();
    for code in codes {
        bit_buf = (bit_buf << 9) | code as u32;
        bit_count += 9;
        while bit_count >= 8 {
            bit_count -= 8;
            lzw_bytes.push((bit_buf >> bit_count) as u8);
            bit_buf &= (1 << bit_count) - 1;
        }
    }
    if bit_count > 0 {
        lzw_bytes.push((bit_buf << (8 - bit_count)) as u8);
    }
    assert_eq!(decode_lzw(&lzw_bytes, true).unwrap(), b"ABA");
}

#[test]
fn clipping_mask_and_extgstate_alpha() {
    let mut out = Vec::new();
    let mut offsets = vec![0usize];
    out.extend_from_slice(b"%PDF-1.4\n");

    let content = "\
q
  10 10 40 40 re W n
  1 0 0 rg
  0 0 100 100 re f
Q
q
  /GS1 gs
  0 0 1 rg
  20 20 60 60 re f
Q
";
    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /ExtGState << /GS1 5 0 R >> >> /Contents 4 0 R >>\nendobj\n",
    );
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{content}\nendstream\nendobj\n",
            content.len()
        )
        .as_bytes(),
    );
    offsets.push(out.len());
    out.extend_from_slice(b"5 0 obj\n<< /Type /ExtGState /ca 0.5 >>\nendobj\n");

    let xref_off = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for &off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );

    let doc = PdfDocument::from_bytes(out).unwrap();
    let page = render_page(
        &doc,
        0,
        &RenderOptions {
            dpi: 72.0,
            ..RenderOptions::default()
        },
    )
    .unwrap();

    // Outside clip and outside blue rect: white (PDF 5, 5 -> img 5, 95)
    assert_eq!(page.pixel_rgba(5, 95), Some([255, 255, 255, 255]));
    // Inside clip only: pure red (PDF 15, 15 -> img 15, 85)
    assert_eq!(page.pixel_rgba(15, 85), Some([255, 0, 0, 255]));
    // Overlap of red + 50% alpha blue: purple (PDF 30, 30 -> img 30, 70)
    let purple = page.pixel_rgba(30, 70).unwrap();
    assert!((purple[0] as i32 - 128).abs() <= 2);
    assert!(purple[1] <= 2);
    assert!((purple[2] as i32 - 128).abs() <= 2);
}

#[test]
fn xobject_form_and_image_with_smask() {
    let mut out = Vec::new();
    let mut offsets = vec![0usize];
    out.extend_from_slice(b"%PDF-1.4\n");

    let content = "\
q 1 0 0 1 10 10 cm /Frm1 Do Q
q 40 0 0 40 50 50 cm /Img1 Do Q
";
    let form_content = "0 1 0 rg 0 0 30 30 re f";
    // 2x2 RGB image: all red
    let rgb = [255u8, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0];
    // 2x2 SMask: top-left opaque, rest transparent
    let smask = [255u8, 0, 0, 0];

    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /XObject << /Frm1 5 0 R /Img1 6 0 R >> >> /Contents 4 0 R >>\nendobj\n",
    );
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{content}\nendstream\nendobj\n",
            content.len()
        )
        .as_bytes(),
    );
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "5 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 20 20] /Length {} >>\nstream\n{form_content}\nendstream\nendobj\n",
            form_content.len()
        )
        .as_bytes(),
    );
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /SMask 7 0 R /Length {} >>\nstream\n",
            rgb.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&rgb);
    out.extend_from_slice(b"\nendstream\nendobj\n");

    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "7 0 obj\n<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >>\nstream\n",
            smask.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&smask);
    out.extend_from_slice(b"\nendstream\nendobj\n");

    let xref_off = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for &off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );

    let doc = PdfDocument::from_bytes(out).unwrap();
    let page = render_page(
        &doc,
        0,
        &RenderOptions {
            dpi: 72.0,
            ..RenderOptions::default()
        },
    )
    .unwrap();

    // Form XObject green square clipped to BBox [0,0,20,20] shifted by (10,10) -> PDF (10..30, 10..30)
    assert_eq!(page.pixel_rgba(20, 80), Some([0, 255, 0, 255]));
    assert_eq!(page.pixel_rgba(35, 80), Some([255, 255, 255, 255]));

    // Image top-left corner (opaque red): PDF (55, 85) -> img (55, 15)
    assert_eq!(page.pixel_rgba(55, 15), Some([255, 0, 0, 255]));
    // Image bottom-right corner (masked transparent -> white): PDF (85, 55) -> img (85, 45)
    assert_eq!(page.pixel_rgba(85, 45), Some([255, 255, 255, 255]));
}

#[test]
fn render_worker_lru_cache_hit() {
    let doc = Arc::new(PdfDocument::from_bytes(build_sample_pdf()).unwrap());
    let worker = RenderWorker::spawn(doc, 4);

    let opts = RenderOptions {
        dpi: 72.0,
        ..RenderOptions::default()
    };
    let first = worker.request_render(0, opts.clone()).unwrap();
    let second = worker.request_render(0, opts).unwrap();

    assert_eq!(worker.cache_len(), 1);
    assert!(Arc::ptr_eq(&first, &second), "second render should hit LRU cache");
}

#[test]
fn p0_cmyk_adobe_app14_conversion() {
    use quire_engine::renderer::cmyk_pixels_to_rgba;

    // White pixel in Adobe-inverted CMYK is (255, 255, 255, 255)
    let white = cmyk_pixels_to_rgba(&[255, 255, 255, 255], true, false);
    assert_eq!(white, vec![255, 255, 255, 255]);

    // Black pixel in Adobe-inverted CMYK is K=0
    let black = cmyk_pixels_to_rgba(&[255, 255, 255, 0], true, false);
    assert_eq!(black, vec![0, 0, 0, 255]);

    // Standard non-Adobe white is (0, 0, 0, 0)
    let std_white = cmyk_pixels_to_rgba(&[0, 0, 0, 0], false, false);
    assert_eq!(std_white, vec![255, 255, 255, 255]);

    // Standard non-Adobe with /Decode invert matches Adobe
    let inv_white = cmyk_pixels_to_rgba(&[255, 255, 255, 255], false, true);
    assert_eq!(inv_white, vec![255, 255, 255, 255]);
}

#[test]
fn p1_annotations_border_and_appearance_stream() {
    let mut out = Vec::new();
    let mut offsets = vec![0usize];
    out.extend_from_slice(b"%PDF-1.4\n");

    let ap_stream = "0 1 0 rg 0 0 20 20 re f";
    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Annots [4 0 R 5 0 R 6 0 R] >>\nendobj\n",
    );
    // Annot 4: Solid border box at (10,10,40,30) with red color
    offsets.push(out.len());
    out.extend_from_slice(
        b"4 0 obj\n<< /Type /Annot /Subtype /Link /Rect [10 10 40 30] /BS << /S /S /W 2 >> /C [1 0 0] >>\nendobj\n",
    );
    // Annot 5: Underline at (10,50,50,60) with blue color
    offsets.push(out.len());
    out.extend_from_slice(
        b"5 0 obj\n<< /Type /Annot /Subtype /Link /Rect [10 50 50 60] /BS << /S /U /W 2 >> /C [0 0 1] >>\nendobj\n",
    );
    // Annot 6: Appearance stream green square at (60,60,80,80)
    offsets.push(out.len());
    out.extend_from_slice(
        b"6 0 obj\n<< /Type /Annot /Subtype /Square /Rect [60 60 80 80] /AP << /N 7 0 R >> >>\nendobj\n",
    );
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "7 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 0 20 20] /Length {} >>\nstream\n{ap_stream}\nendstream\nendobj\n",
            ap_stream.len()
        )
        .as_bytes(),
    );

    let xref_off = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for &off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );

    let doc = PdfDocument::from_bytes(out).unwrap();
    let page = render_page(
        &doc,
        0,
        &RenderOptions {
            dpi: 72.0,
            ..RenderOptions::default()
        },
    )
    .unwrap();

    // Red top border of annot 4: PDF (25, 29) -> img (25, 71)
    assert_eq!(page.pixel_rgba(25, 71), Some([255, 0, 0, 255]));
    // Blue underline of annot 5: PDF (30, 50) -> img (30, 50)
    assert_eq!(page.pixel_rgba(30, 50), Some([0, 0, 255, 255]));
    // Green /AP /N square of annot 6: PDF (70, 70) -> img (70, 30)
    assert_eq!(page.pixel_rgba(70, 30), Some([0, 255, 0, 255]));
}

#[test]
fn p2_gbk_pdf_name_decoding() {
    // /#CB#CE#CC#E5 is GBK/GB18030 for "宋体"
    let mut lex = Lexer::new(b"/#CB#CE#CC#E5");
    assert_eq!(
        parse_object(&mut lex).unwrap(),
        PdfObject::Name("宋体".to_string())
    );
}

#[test]
fn p3_axial_shading_and_pattern_type2() {
    let mut out = Vec::new();
    let mut offsets = vec![0usize];
    out.extend_from_slice(b"%PDF-1.4\n");

    let content = "\
q 0 50 100 50 re W n /Sh0 sh Q
/Pattern cs /P0 scn 0 0 100 50 re f
";
    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /Shading << /Sh0 5 0 R >> /Pattern << /P0 6 0 R >> >> /Contents 4 0 R >>\nendobj\n",
    );
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{content}\nendstream\nendobj\n",
            content.len()
        )
        .as_bytes(),
    );
    // Red -> Blue horizontal axial shading over x in [0, 100]
    offsets.push(out.len());
    out.extend_from_slice(
        b"5 0 obj\n<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 100 0] /Extend [true true] /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >> >>\nendobj\n",
    );
    // PatternType 2 wrapping the same shading
    offsets.push(out.len());
    out.extend_from_slice(
        b"6 0 obj\n<< /Type /Pattern /PatternType 2 /Shading 5 0 R >>\nendobj\n",
    );

    let xref_off = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for &off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );

    let doc = PdfDocument::from_bytes(out).unwrap();
    let page = render_page(
        &doc,
        0,
        &RenderOptions {
            dpi: 72.0,
            ..RenderOptions::default()
        },
    )
    .unwrap();
    assert_eq!(page.diagnostics.executed_ops, page.diagnostics.total_ops);

    // Top band (sh): left is red, mid is purple, right is blue
    let tl = page.pixel_rgba(2, 25).unwrap();
    let tm = page.pixel_rgba(50, 25).unwrap();
    let tr = page.pixel_rgba(98, 25).unwrap();
    assert!(tl[0] > 230 && tl[2] < 25, "left should be red: {tl:?}");
    assert!(tm[0] > 100 && tm[2] > 100, "mid should be purple: {tm:?}");
    assert!(tr[2] > 230 && tr[0] < 25, "right should be blue: {tr:?}");

    // Bottom band (PatternType 2): left is red, right is blue
    let bl = page.pixel_rgba(2, 75).unwrap();
    let br = page.pixel_rgba(98, 75).unwrap();
    assert!(bl[0] > 230 && bl[2] < 25, "pattern left should be red: {bl:?}");
    assert!(br[2] > 230 && br[0] < 25, "pattern right should be blue: {br:?}");
}

#[test]
fn p4_encrypt_flag_detection() {
    let mut out = build_minimal_pdf("[0 0 100 100]", "1 0 0 rg 0 0 50 50 re f");
    let prev_xref = {
        let s = String::from_utf8_lossy(&out);
        let idx = s.rfind("startxref").unwrap();
        s[idx + 9..]
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<usize>()
            .unwrap()
    };
    let enc_off = out.len();
    out.extend_from_slice(b"5 0 obj\n<< /Filter /Standard /V 1 /R 2 >>\nendobj\n");
    let xref2 = out.len();
    out.extend_from_slice(
        format!(
            "xref\n5 1\n{enc_off:010} 00000 n \ntrailer\n<< /Size 6 /Root 1 0 R /Encrypt 5 0 R /Prev {prev_xref} >>\nstartxref\n{xref2}\n%%EOF\n"
        )
        .as_bytes(),
    );

    let doc = PdfDocument::from_bytes(out).unwrap();
    assert!(doc.is_encrypted());
    let page = render_page(&doc, 0, &RenderOptions::default()).unwrap();
    assert!(
        page.diagnostics
            .unsupported_counts
            .contains_key(&(DiagnosticCategory::Other, "Encrypt".to_string()))
    );
}

#[test]
fn type3_font_matrix_widths_d0_d1_and_resources() {
    // Type 3 font with negative-Y FontMatrix [1/2048 0 0 -1/2048 0 0] and glyph-space Widths.
    // Glyph 'A' (code 65): d1 (ignores inner green fill, inherits outer red fill).
    // Glyph 'B' (code 66): d0 (honors inner blue fill via font-level Form XObject resource).
    let mut out = Vec::new();
    let mut offsets = vec![0usize];
    out.extend_from_slice(b"%PDF-1.4\n");

    let content = "1 0 0 rg BT /T3 40 Tf 1 0 0 1 10 60 Tm (AB) Tj ET";
    // In font space with Y flipped (-1/2048), y in [-2048, 0] maps upward above baseline y=60.
    // Width = 2048 -> advances by 2048 * (1/2048) * 40 = 40 pt.
    let cp_a = "2048 0 0 -2048 2048 0 d1 0 1 0 rg 0 -2048 1536 2048 re f";
    let cp_b = "2048 0 d0 /Box Do";
    let form_box = "0 0 1 rg 0 -2048 1536 2048 re f";

    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 120 120] /Resources << /Font << /T3 5 0 R >> >> /Contents 4 0 R >>\nendobj\n",
    );
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{content}\nendstream\nendobj\n",
            content.len()
        )
        .as_bytes(),
    );
    offsets.push(out.len());
    out.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type3 /FontBBox [0 -2048 2048 0] /FontMatrix [0.00048828125 0 0 -0.00048828125 0 0] /FirstChar 65 /LastChar 66 /Widths [2048 2048] /Encoding << /Type /Encoding /Differences [65 /gA /gB] >> /CharProcs << /gA 6 0 R /gB 7 0 R >> /Resources << /XObject << /Box 8 0 R >> >> >>\nendobj\n",
    );
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "6 0 obj\n<< /Length {} >>\nstream\n{cp_a}\nendstream\nendobj\n",
            cp_a.len()
        )
        .as_bytes(),
    );
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "7 0 obj\n<< /Length {} >>\nstream\n{cp_b}\nendstream\nendobj\n",
            cp_b.len()
        )
        .as_bytes(),
    );
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "8 0 obj\n<< /Type /XObject /Subtype /Form /BBox [0 -2048 2048 0] /Length {} >>\nstream\n{form_box}\nendstream\nendobj\n",
            form_box.len()
        )
        .as_bytes(),
    );

    let xref_off = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for &off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );

    let doc = PdfDocument::from_bytes(out).unwrap();
    let page = render_page(
        &doc,
        0,
        &RenderOptions {
            dpi: 72.0,
            ..RenderOptions::default()
        },
    )
    .unwrap();

    assert!(
        page.diagnostics.unsupported_counts.is_empty(),
        "unexpected unsupported features: {:?}",
        page.diagnostics.unsupported_counts
    );

    // Glyph A: PDF x in [10, 40], y in [60, 100] -> img (25, 40) must be RED (d1 ignored inner green).
    assert_eq!(page.pixel_rgba(25, 40), Some([255, 0, 0, 255]));
    // Gap between A and B: PDF x in [40, 50] -> img (45, 40) must be WHITE.
    assert_eq!(page.pixel_rgba(45, 40), Some([255, 255, 255, 255]));
    // Glyph B: PDF x in [50, 80], y in [60, 100] -> img (65, 40) must be BLUE (d0 honored inner Form XObject blue).
    assert_eq!(page.pixel_rgba(65, 40), Some([0, 0, 255, 255]));
}

fn build_minimal_cid_cff(cid: u16) -> Vec<u8> {
    fn push_index(out: &mut Vec<u8>, items: &[&[u8]]) {
        out.extend_from_slice(&(items.len() as u16).to_be_bytes());
        if items.is_empty() {
            return;
        }
        let total: usize = items.iter().map(|s| s.len()).sum();
        if total + 1 <= 255 {
            out.push(1); // offSize = 1
            let mut off = 1u8;
            out.push(off);
            for item in items {
                off += item.len() as u8;
                out.push(off);
            }
        } else {
            out.push(2); // offSize = 2
            let mut off = 1u16;
            out.extend_from_slice(&off.to_be_bytes());
            for item in items {
                off += item.len() as u16;
                out.extend_from_slice(&off.to_be_bytes());
            }
        }
        for item in items {
            out.extend_from_slice(item);
        }
    }

    fn push_dict_i32(out: &mut Vec<u8>, v: i32) {
        out.push(29);
        out.extend_from_slice(&v.to_be_bytes());
    }

    fn build_top_dict(charset_off: i32, charstrings_off: i32, fdarray_off: i32, fdselect_off: i32) -> Vec<u8> {
        let mut d = Vec::new();
        // ROS: SID 391 ("Adobe"), SID 392 ("Identity"), supplement 0
        push_dict_i32(&mut d, 391);
        push_dict_i32(&mut d, 392);
        push_dict_i32(&mut d, 0);
        d.extend_from_slice(&[12, 30]);
        // charset
        push_dict_i32(&mut d, charset_off);
        d.push(15);
        // CharStrings
        push_dict_i32(&mut d, charstrings_off);
        d.push(17);
        // FDArray
        push_dict_i32(&mut d, fdarray_off);
        d.extend_from_slice(&[12, 36]);
        // FDSelect
        push_dict_i32(&mut d, fdselect_off);
        d.extend_from_slice(&[12, 37]);
        d
    }

    let make_cff = |charset_off: i32, charstrings_off: i32, fdarray_off: i32, fdselect_off: i32| {
        let mut cff = Vec::new();
        // Header: major=1, minor=0, hdrSize=4, offSize=1
        cff.extend_from_slice(&[1, 0, 4, 1]);
        // Name INDEX
        push_index(&mut cff, &[b"TestCFF"]);
        // Top DICT INDEX
        let top_dict = build_top_dict(charset_off, charstrings_off, fdarray_off, fdselect_off);
        push_index(&mut cff, &[&top_dict]);
        // String INDEX: SID 391 = "Adobe", SID 392 = "Identity"
        push_index(&mut cff, &[b"Adobe", b"Identity"]);
        // Global Subr INDEX (empty)
        push_index(&mut cff, &[]);

        // Charset (format 0, GID 1 -> `cid`)
        let c_off = cff.len() as i32;
        cff.push(0);
        cff.extend_from_slice(&cid.to_be_bytes());

        // FDSelect (format 3, 1 range: [0..2) -> FD 0)
        let fds_off = cff.len() as i32;
        cff.extend_from_slice(&[3, 0, 1, 0, 0, 0, 0, 2]);

        // CharStrings INDEX (GID 0 = .notdef, GID 1 = filled 800x800 square at (100, 100))
        let cs_off = cff.len() as i32;
        let cs_notdef: &[u8] = &[14]; // endchar
        let mut cs_box = Vec::new();
        // 100 100 rmoveto
        cs_box.extend_from_slice(&[28, 0, 100, 28, 0, 100, 21]);
        // 800 hlineto, 800 vlineto, -800 hlineto, endchar
        cs_box.extend_from_slice(&[28, 3, 32, 6]);
        cs_box.extend_from_slice(&[28, 3, 32, 7]);
        cs_box.extend_from_slice(&[28, 0xFC, 0xE0, 6]);
        cs_box.push(14);
        push_index(&mut cff, &[cs_notdef, &cs_box]);

        // FDArray INDEX (1 Font DICT with Private size=0, offset=0)
        let fda_off = cff.len() as i32;
        let fd_dict: &[u8] = &[139, 139, 18]; // Private: 0 0
        push_index(&mut cff, &[fd_dict]);

        (cff, c_off, cs_off, fda_off, fds_off)
    };

    let (_, c_off, cs_off, fda_off, fds_off) = make_cff(0, 0, 0, 0);
    let (cff, _, _, _, _) = make_cff(c_off, cs_off, fda_off, fds_off);
    cff
}

#[test]
fn cid_font_type0c_raw_cff_renders_glyphs() {
    let cff = build_minimal_cid_cff(0x0042);
    let mut out = Vec::new();
    let mut offsets = vec![0usize];
    out.extend_from_slice(b"%PDF-1.7\n");

    let content = "0 0 1 rg BT /F0 50 Tf 1 0 0 1 10 20 Tm <0042> Tj ET";

    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /Font << /F0 5 0 R >> >> /Contents 4 0 R >>\nendobj\n",
    );
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{content}\nendstream\nendobj\n",
            content.len()
        )
        .as_bytes(),
    );
    offsets.push(out.len());
    out.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type0 /BaseFont /FAAAAA+TestCFF /Encoding /Identity-H /DescendantFonts [6 0 R] >>\nendobj\n",
    );
    offsets.push(out.len());
    out.extend_from_slice(
        b"6 0 obj\n<< /Type /Font /Subtype /CIDFontType0 /BaseFont /FAAAAA+TestCFF /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 7 0 R /DW 1000 >>\nendobj\n",
    );
    offsets.push(out.len());
    out.extend_from_slice(
        b"7 0 obj\n<< /Type /FontDescriptor /FontName /FAAAAA+TestCFF /Flags 4 /FontBBox [0 0 1000 1000] /FontFile3 8 0 R >>\nendobj\n",
    );
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "8 0 obj\n<< /Subtype /CIDFontType0C /Length {} >>\nstream\n",
            cff.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&cff);
    out.extend_from_slice(b"\nendstream\nendobj\n");

    let xref_off = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for &off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );

    let doc = PdfDocument::from_bytes(out).unwrap();
    let page = render_page(
        &doc,
        0,
        &RenderOptions {
            dpi: 72.0,
            ..RenderOptions::default()
        },
    )
    .unwrap();

    assert!(
        page.diagnostics.unsupported_counts.is_empty(),
        "unexpected unsupported features: {:?}",
        page.diagnostics.unsupported_counts
    );

    // Glyph occupies PDF x in [15, 55], y in [25, 65] -> img (35, 55) must be BLUE.
    assert_eq!(page.pixel_rgba(35, 55), Some([0, 0, 255, 255]));
    // Outside glyph -> WHITE.
    assert_eq!(page.pixel_rgba(5, 5), Some([255, 255, 255, 255]));
}
