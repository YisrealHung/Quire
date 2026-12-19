use flate2::Compression;
use flate2::write::ZlibEncoder;
use std::io::Write;

/// Generates a self-contained PDF 1.4 sample exercising Phase 1 vector
/// graphics, FlateDecode compression, transforms, CMYK/RGB colors, and an
/// intentional unsupported text block (`BT`/`Tf`/`Td`/`Tj`/`ET`) for testing
/// the Phase 2 diagnostic inspector.
pub fn build_sample_pdf() -> Vec<u8> {
    let content_raw = "\
q
  0.98 0.96 0.92 rg
  0 0 400 300 re f
Q
% Bottom-left red square (verifies PDF bottom-left origin)
q
  0.85 0.20 0.20 rg
  20 20 80 80 re f
Q
% Top-right blue square (verifies Y-axis inversion)
q
  0.15 0.35 0.80 rg
  300 200 80 80 re f
Q
% Green dashed cubic Bezier wave
q
  0.10 0.60 0.30 RG
  4 w
  [10 5] 0 d
  30 150 m
  130 260 270 40 370 150 c
  S
Q
% Transformed gold diamond using q ... cm ... Q
q
  0.7071 0.7071 -0.7071 0.7071 200 150 cm
  0.95 0.75 0.15 rg
  0.30 0.20 0.05 RG
  2 w
  -30 -30 60 60 re B
Q
% CMYK color bar near bottom
q
  0.8 0.1 0.0 0.1 k
  130 30 140 28 re f
Q
% Intentional unsupported text block for Phase 2 diagnostics
BT
  /F1 18 Tf
  50 250 Td
  (Hello Quire) Tj
ET
";

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(content_raw.as_bytes())
        .expect("zlib compress");
    let compressed = encoder.finish().expect("zlib finish");

    let mut out = Vec::new();
    let mut offsets = vec![0usize];

    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    // 1: Catalog
    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // 2: Pages
    offsets.push(out.len());
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

    // 3: Page
    offsets.push(out.len());
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>\nendobj\n",
    );

    // 4: Compressed content stream
    offsets.push(out.len());
    let header = format!(
        "4 0 obj\n<< /Filter /FlateDecode /Length {} >>\nstream\n",
        compressed.len()
    );
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&compressed);
    out.extend_from_slice(b"\nendstream\nendobj\n");

    // 5: Standard Type1 Font (for resource diagnostics)
    offsets.push(out.len());
    out.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
    );

    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for &off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );

    out
}
