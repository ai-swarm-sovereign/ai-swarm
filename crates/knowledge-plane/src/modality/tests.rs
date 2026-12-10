use super::*;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use std::io::Write;

#[tokio::test]
async fn test_modality_extractors_txt_md_json_csv_and_rust_source() {
    let registry = ModalityRegistry::with_defaults(None);

    let txt = registry
        .extract("notes.txt", Some("text/plain"), b"Plain text notes.\n")
        .await
        .unwrap();
    assert_eq!(txt.modality, DocumentModality::PlainText);
    assert_eq!(txt.sections[0].heading, "root");
    assert!(txt.normalized_text.contains("Plain text notes."));

    let md = registry
        .extract(
            "guide.md",
            None,
            b"# Architecture\n\nOverview.\n\n## Failover\n\nReplay KV.\n",
        )
        .await
        .unwrap();
    assert_eq!(md.modality, DocumentModality::Markdown);
    assert!(md.sections.iter().any(|s| s.heading == "Architecture"));
    assert!(md
        .sections
        .iter()
        .any(|s| s.heading == "Architecture > Failover"));

    let json_doc = registry
        .extract(
            "config.json",
            Some("application/json"),
            br#"{"cluster":{"timeout_ms":5000},"model":"qwen"}"#,
        )
        .await
        .unwrap();
    assert_eq!(json_doc.modality, DocumentModality::Json);
    assert!(json_doc.sections.iter().any(|s| s.heading == "$.cluster"));
    assert!(json_doc.sections.iter().any(|s| s.heading == "$.model"));

    let csv_doc = registry
        .extract(
            "peers.csv",
            Some("text/csv"),
            b"name,role,note\nalpha,prefill,\"fast, local\"\nbeta,decode,remote\n",
        )
        .await
        .unwrap();
    assert_eq!(csv_doc.modality, DocumentModality::Csv);
    assert!(csv_doc
        .normalized_text
        .contains("name=alpha, role=prefill, note=fast, local"));
    assert!(csv_doc.sections[0].heading.starts_with("rows 1.."));

    let rs_src = registry
        .extract(
            "lib.rs",
            None,
            b"pub struct Router {\n    cap: usize,\n}\n\npub fn route_peer(id: &str) -> bool {\n    !id.is_empty()\n}\n",
        )
        .await
        .unwrap();
    assert_eq!(rs_src.modality, DocumentModality::SourceCode);
    assert!(rs_src.sections.iter().any(|s| s.heading == "Router"));
    assert!(rs_src.sections.iter().any(|s| s.heading == "route_peer"));
}

#[tokio::test]
async fn test_pure_rust_pdf_extractor_parses_raw_and_flatedecode_streams() {
    let registry = ModalityRegistry::with_defaults(None);

    let stream1 = b"BT /F1 12 Tf (Swarm QUIC mTLS) Tj ET";
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(b"BT /F1 12 Tf [(TurboQuant ) -180 (KV Cache)] TJ ET")
        .unwrap();
    let stream2 = encoder.finish().unwrap();

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    pdf.extend_from_slice(b"1 0 obj\n<< /Length ");
    pdf.extend_from_slice(stream1.len().to_string().as_bytes());
    pdf.extend_from_slice(b" >>\nstream\n");
    pdf.extend_from_slice(stream1);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    pdf.extend_from_slice(b"2 0 obj\n<< /Filter /FlateDecode /Length ");
    pdf.extend_from_slice(stream2.len().to_string().as_bytes());
    pdf.extend_from_slice(b" >>\nstream\n");
    pdf.extend_from_slice(&stream2);
    pdf.extend_from_slice(b"\nendstream\nendobj\n%%EOF\n");

    let doc = registry
        .extract("paper.pdf", Some("application/pdf"), &pdf)
        .await
        .unwrap();
    assert_eq!(doc.modality, DocumentModality::Pdf);
    assert_eq!(doc.sections.len(), 2);
    assert_eq!(doc.sections[0].heading, "Page 1");
    assert!(doc.sections[0].body.contains("Swarm QUIC mTLS"));
    assert_eq!(doc.sections[1].heading, "Page 2");
    assert!(doc.sections[1].body.contains("TurboQuant KV Cache"));

    assert!(registry
        .extract("ignore.pdf", Some("application/pdf"), b"not a pdf")
        .await
        .is_err());
}

#[tokio::test]
async fn test_pdf_extractor_decodes_flatedecode_page_streams_and_ignores_font_and_objstm_headers() {
    let registry = ModalityRegistry::with_defaults(None);

    let mut enc1 = ZlibEncoder::new(Vec::new(), Compression::default());
    enc1.write_all(b"BT /F1 12 Tf (Hydrogen PDF Page One) Tj ET")
        .unwrap();
    let page1_stream = enc1.finish().unwrap();

    let mut enc2 = ZlibEncoder::new(Vec::new(), Compression::default());
    enc2.write_all(b"BT /F1 12 Tf [(Hydrogen ) -50 (PDF Page Two)] TJ ET")
        .unwrap();
    let page2_stream = enc2.finish().unwrap();

    // Font Type1C / CMap / Metadata / ObjStm streams that must NEVER leak into extracted text.
    let font_stream = b"BT (FONT_TYPE1C_GARBAGE_HEADER) Tj ET";
    let meta_stream = b"BT (XMP_METADATA_GARBAGE) Tj ET";
    let objstm_stream = b"BT (OBJSTM_INTERNAL_GARBAGE) Tj ET";

    // Build a valid PDF with catalog, page tree, xref, and trailer so lopdf parses it.
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.5\n");
    let mut offsets = [0usize; 9];

    let mut push_obj = |id: usize, body: &[u8]| {
        offsets[id] = pdf.len();
        pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    };

    push_obj(1, b"<< /Type /Catalog /Pages 2 0 R /Metadata 7 0 R >>");
    push_obj(2, b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>");
    push_obj(3, b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>");
    push_obj(4, b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>");

    let mut s5 = format!(
        "<< /Filter [/FlateDecode] /Length {} >>\nstream\n",
        page1_stream.len()
    )
    .into_bytes();
    s5.extend_from_slice(&page1_stream);
    s5.extend_from_slice(b"\nendstream");
    push_obj(5, &s5);

    let mut s6 = format!(
        "<< /Filter /FlateDecode /Length {} >>\nstream\n",
        page2_stream.len()
    )
    .into_bytes();
    s6.extend_from_slice(&page2_stream);
    s6.extend_from_slice(b"\nendstream");
    push_obj(6, &s6);

    let mut s7 = format!(
        "<< /Type /Metadata /Subtype /XML /Length {} >>\nstream\n",
        meta_stream.len()
    )
    .into_bytes();
    s7.extend_from_slice(meta_stream);
    s7.extend_from_slice(b"\nendstream");
    push_obj(7, &s7);

    let mut s8 = format!(
        "<< /Subtype /Type1C /Length {} >>\nstream\n",
        font_stream.len()
    )
    .into_bytes();
    s8.extend_from_slice(font_stream);
    s8.extend_from_slice(b"\nendstream");
    push_obj(8, &s8);

    let xref_pos = pdf.len();
    pdf.extend_from_slice(b"xref\n0 9\n0000000000 65535 f \n");
    for off in &offsets[1..] {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!("trailer\n<< /Size 9 /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n").as_bytes(),
    );

    let doc = registry
        .extract("spec.pdf", Some("application/pdf"), &pdf)
        .await
        .unwrap();
    assert_eq!(doc.modality, DocumentModality::Pdf);
    assert_eq!(doc.sections.len(), 2);
    assert_eq!(doc.sections[0].heading, "Page 1");
    assert!(doc.sections[0].body.contains("Hydrogen PDF Page One"));
    assert_eq!(doc.sections[1].heading, "Page 2");
    assert!(doc.sections[1].body.contains("Hydrogen PDF Page Two"));
    assert!(!doc.normalized_text.contains("FONT_TYPE1C_GARBAGE_HEADER"));
    assert!(!doc.normalized_text.contains("XMP_METADATA_GARBAGE"));

    // Also ensure trailer-less synthetic fallback ignores font/metadata/objstm streams and raw catalog text.
    let mut synthetic_pdf = Vec::new();
    synthetic_pdf.extend_from_slice(b"%PDF-1.4\n");
    synthetic_pdf.extend_from_slice(
        format!(
            "1 0 obj\n<< /Type /ObjStm /Length {} >>\nstream\n",
            objstm_stream.len()
        )
        .as_bytes(),
    );
    synthetic_pdf.extend_from_slice(objstm_stream);
    synthetic_pdf.extend_from_slice(b"\nendstream\nendobj\n");
    synthetic_pdf.extend_from_slice(b"2 0 obj\n<< /Length 36 >>\nstream\nBT /F1 12 Tf (Clean Fallback) Tj ET\nendstream\nendobj\n%%EOF\n");
    let synth_doc = registry
        .extract("fallback.pdf", Some("application/pdf"), &synthetic_pdf)
        .await
        .unwrap();
    assert!(synth_doc.normalized_text.contains("Clean Fallback"));
    assert!(!synth_doc
        .normalized_text
        .contains("OBJSTM_INTERNAL_GARBAGE"));
}

struct MockMediaCaptionHook;

#[async_trait]
impl MediaCaptionHook for MockMediaCaptionHook {
    async fn caption_media(
        &self,
        filename: &str,
        modality: DocumentModality,
        _raw_bytes: &[u8],
        _metadata: &BTreeMap<String, String>,
    ) -> crate::Result<Option<String>> {
        Ok(Some(format!("Captioned {filename} ({:?})", modality)))
    }
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&[0, 0, 0, 0]);
    out
}

#[tokio::test]
async fn test_image_png_and_audio_wav_metadata_and_caption_hook() {
    let registry = ModalityRegistry::with_defaults(Some(Arc::new(MockMediaCaptionHook)));

    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&640u32.to_be_bytes());
    ihdr.extend_from_slice(&480u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    png.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
    png.extend_from_slice(&png_chunk(
        b"tEXt",
        b"Description\0Cluster topology diagram",
    ));
    png.extend_from_slice(&png_chunk(b"IEND", &[]));

    let img_doc = registry
        .extract("topology.png", Some("image/png"), &png)
        .await
        .unwrap();
    assert_eq!(img_doc.modality, DocumentModality::Image);
    assert!(img_doc.normalized_text.contains("640x480"));
    assert!(img_doc.normalized_text.contains("Cluster topology diagram"));
    assert!(img_doc
        .normalized_text
        .contains("Captioned topology.png (Image)"));

    let mut wav = Vec::new();
    let pcm_bytes = vec![0u8; 32_000]; // 1.0 sec at 16 kHz mono 16-bit
    let mut info_subchunk = Vec::new();
    info_subchunk.extend_from_slice(b"INFO");
    info_subchunk.extend_from_slice(b"INAM");
    let title = b"Standup Brief\0";
    info_subchunk.extend_from_slice(&(title.len() as u32).to_le_bytes());
    info_subchunk.extend_from_slice(title);
    let total_riff_size = 4 + (8 + 16) + (8 + pcm_bytes.len()) + (8 + info_subchunk.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(total_riff_size as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&16_000u32.to_le_bytes()); // sample rate
    wav.extend_from_slice(&32_000u32.to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(pcm_bytes.len() as u32).to_le_bytes());
    wav.extend_from_slice(&pcm_bytes);
    wav.extend_from_slice(b"LIST");
    wav.extend_from_slice(&(info_subchunk.len() as u32).to_le_bytes());
    wav.extend_from_slice(&info_subchunk);

    let wav_doc = registry
        .extract("brief.wav", Some("audio/wav"), &wav)
        .await
        .unwrap();
    assert_eq!(wav_doc.modality, DocumentModality::Audio);
    assert!(wav_doc.normalized_text.contains("16000"));
    assert!(wav_doc.normalized_text.contains("Standup Brief"));
    assert!(wav_doc
        .normalized_text
        .contains("Captioned brief.wav (Audio)"));
}
