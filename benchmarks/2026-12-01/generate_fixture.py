#!/usr/bin/env python3
"""Deterministically generate identical benchmark fixtures for Old Skill vs WordX."""

import json
import os
import shutil
import struct
import sys
import tempfile
import zipfile
import zlib

sys.dont_write_bytecode = True

DEFAULT_BENCH_ROOT = os.path.join(tempfile.gettempdir(), "wordx_bench")
OUT_ROOT = os.environ.get("WORDX_BENCH_DIR", DEFAULT_BENCH_ROOT)


def make_png(width: int, height: int, rgba: tuple[int, int, int, int]) -> bytes:
    """Build a valid minimal RGBA PNG image using Python stdlib only."""
    r, g, b, a = rgba
    raw_row = b"\x00" + bytes([r, g, b, a]) * width
    raw = raw_row * height
    compressed = zlib.compress(raw, level=6)

    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", compressed)
        + chunk(b"IEND", b"")
    )


def zotero_field_runs(item_key: str, cite_label: str, title: str, author_family: str, year: int) -> str:
    payload = {
        "citationID": f"cit_{item_key}",
        "properties": {"formattedCitation": cite_label, "plainCitation": cite_label},
        "citationItems": [
            {
                "id": item_key,
                "uris": [f"http://zotero.org/users/1/items/{item_key}"],
                "itemData": {
                    "id": item_key,
                    "type": "article-journal",
                    "title": title,
                    "author": [{"family": author_family, "given": "R."}],
                    "issued": {"date-parts": [[year]]},
                },
            }
        ],
        "schema": "https://github.com/citation-style-language/schema/raw/master/csl-citation.json",
    }
    instr = " ADDIN ZOTERO_ITEM CSL_CITATION " + json.dumps(payload, separators=(",", ":")) + " "
    escaped_instr = (
        instr.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
    )
    return (
        '<w:r><w:fldChar w:fldCharType="begin"/></w:r>'
        f'<w:r><w:instrText xml:space="preserve">{escaped_instr}</w:instrText></w:r>'
        '<w:r><w:fldChar w:fldCharType="separate"/></w:r>'
        f'<w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>{cite_label}</w:t></w:r>'
        '<w:r><w:fldChar w:fldCharType="end"/></w:r>'
    )


def rpr_tnr(italic: bool = False, bold: bool = False) -> str:
    tags = '<w:rFonts w:ascii="Times New Roman" w:eastAsia="宋体" w:hAnsi="Times New Roman" w:cs="Times New Roman"/>'
    if bold:
        tags += "<w:b/><w:bCs/>"
    if italic:
        tags += "<w:i/><w:iCs/>"
    tags += '<w:sz w:val="24"/><w:szCs w:val="24"/>'
    return f"<w:rPr>{tags}</w:rPr>"


def omml_var(sym: str, sup: str | None = None, sub: str | None = None) -> str:
    def mr(t: str) -> str:
        return f'<m:r><m:rPr><m:sty m:val="p"/></m:rPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>{t}</m:t></m:r>'

    def mvar(t: str) -> str:
        return f'<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>{t}</m:t></m:r>'

    if sup is not None:
        return f"<m:oMath><m:sSup><m:e>{mvar(sym)}</m:e><m:sup>{mr(sup)}</m:sup></m:sSup></m:oMath>"
    if sub is not None:
        return f"<m:oMath><m:sSub><m:e>{mvar(sym)}</m:e><m:sub>{mr(sub)}</m:sub></m:sSub></m:oMath>"
    return f"<m:oMath>{mvar(sym)}</m:oMath>"


def build_document_xml() -> str:
    z1 = zotero_field_runs("CHEMKE2022", "[1]", "Hadley cell weakening under GHG forcing", "Chemke", 2022)
    z2 = zotero_field_runs("HELD2000", "[2]", "Nonlinear Hadley circulation theory", "Held", 2000)
    z3 = zotero_field_runs("SU2024", "[3]", "Hemispheric overturning decomposition", "Su", 2024)

    eq1 = (
        '<m:oMathPara><m:oMath>'
        '<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>ψ</m:t></m:r>'
        '<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t> = </m:t></m:r>'
        '<m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>F</m:t></m:r>'
        '<m:sSub><m:e><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>A</m:t></m:r></m:e>'
        '<m:sub><m:r><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr><m:t>HT</m:t></m:r></m:sub></m:sSub>'
        '</m:oMath></m:oMathPara>'
    )
    eq_inline = omml_var("χ", sup="KE")

    fig_p = (
        '<w:p><w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0" '
        'xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" '
        'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" '
        'xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" '
        'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
        '<wp:extent cx="3200400" cy="1800000"/>'
        '<wp:docPr id="1" name="Figure 1"/>'
        '<a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">'
        '<pic:pic><pic:nvPicPr><pic:cNvPr id="0" name="fig1_old.png"/><pic:cNvPicPr/></pic:nvPicPr>'
        '<pic:blipFill><a:blip r:embed="rIdImg1"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>'
        '<pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="3200400" cy="1800000"/></a:xfrm>'
        '<a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>'
        '</pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>'
    )

    table_xml = (
        '<w:tbl>'
        '<w:tblPr><w:tblStyle w:val="TableGrid"/><w:tblW w:w="0" w:type="auto"/></w:tblPr>'
        '<w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>'
        '<w:tr><w:tc><w:p><w:r><w:t>Ensemble</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Period</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Trend</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Significance</w:t></w:r></w:p></w:tc></w:tr>'
        '<w:tr><w:tc><w:p><w:r><w:t>CMIP6-MMM</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>1970-2020</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>-24.10</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>P = 0.04</w:t></w:r></w:p></w:tc></w:tr>'
        '<w:tr><w:tc><w:p><w:r><w:t>ERA5</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>1979-2020</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>-18.45</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>p = 0.03</w:t></w:r></w:p></w:tc></w:tr>'
        '</w:tbl>'
    )

    paras = [
        f'<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r>{rpr_tnr(bold=True)}<w:t>Anthropogenic Weakening of the Northern Hemisphere Hadley Circulation</w:t></w:r></w:p>',
        f'<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r>{rpr_tnr(bold=True)}<w:t>1. Introduction</w:t></w:r></w:p>',
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">Recent multi-model assessments demonstrate that greenhouse gas (GHG) forcing alters the Northern Hemisphere (NH) Hadley circulation </w:t></w:r>{z1}<w:r>{rpr_tnr()}<w:t xml:space="preserve"> consistent with scaling theory </w:t></w:r>{z2}<w:r>{rpr_tnr()}<w:t>.</w:t></w:r></w:p>',
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">Previous decompositions attributed asymmetric overturning changes to radiative imbalances across 1979</w:t></w:r><w:r><w:noBreakHyphen/></w:r><w:r>{rpr_tnr()}<w:t xml:space="preserve">2014 </w:t></w:r>{z3}<w:r>{rpr_tnr()}<w:t>.</w:t></w:r></w:p>',
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">Key scaling sensitivity parameter </w:t></w:r><w:r>{rpr_tnr()}<w:sym w:font="Symbol" w:char="F061"/></w:r><w:r>{rpr_tnr()}<w:t xml:space="preserve"> governs tropopause feedback intensity.</w:t></w:r></w:p>',
        f'<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r>{rpr_tnr(bold=True)}<w:t>2. Methods</w:t></w:r></w:p>',
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">We diagnose the meridional mass streamfunction using standard atmospheric reanalysis profiles and energetic decomposition </w:t></w:r><w:ins w:id="99" w:author="Collaborator" w:date="2026-11-28T10:00:00Z"><w:r>{rpr_tnr()}<w:t>across 38 CMIP6 models</w:t></w:r></w:ins><w:r>{rpr_tnr()}<w:t>.</w:t></w:r></w:p>',
        f'<w:p>{eq1}</w:p>',
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">Kinetic energy exchange term </w:t></w:r>{eq_inline}<w:r>{rpr_tnr()}<w:t xml:space="preserve"> enters the Kuo–Eliassen solver in Section 2.</w:t></w:r></w:p>',
        f'<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r>{rpr_tnr(bold=True)}<w:t>3. Results</w:t></w:r></w:p>',
        (
            f'<w:p><w:commentRangeStart w:id="1"/>'
            f'<w:r>{rpr_tnr()}<w:t xml:space="preserve">Across CMIP6 simulations during 1970-2020, the NH Hadley circulation weakens moderately across the winter peak with P = 0.04 </w:t></w:r>'
            f'{z1}'
            f'<w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r>'
            f'<w:r>{rpr_tnr()}<w:t>.</w:t></w:r></w:p>'
        ),
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">哈德莱环流强度变化在北半球表现明显。</w:t></w:r></w:p>',
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">The multi-model mean anomaly reaches -30.32 kg/s^2 over 1970-2020 under historical forcing.</w:t></w:r></w:p>',
        table_xml,
        fig_p,
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">Figure 1. Multi-model ensemble trend over 1970–2020.</w:t></w:r></w:p>',
        f'<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r>{rpr_tnr(bold=True)}<w:t>4. Discussion</w:t></w:r></w:p>',
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">Further sensitivity experiments confirm that eddy momentum flux divergence stabilizes tropical overturning.</w:t></w:r></w:p>',
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">Regional sea surface temperature gradients modulate the meridional heat transport response.</w:t></w:r></w:p>',
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">Stratospheric cooling exhibits secondary influence relative to upper-tropospheric warming.</w:t></w:r></w:p>',
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">Cloud radiative feedbacks amplify inter-hemispheric energy asymmetry in coupled simulations.</w:t></w:r></w:p>',
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">Boundary layer moisture transport supplies latent heat across subtropical convergence zones.</w:t></w:r></w:p>',
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">Data availability statements and analysis code repositories will be archived upon acceptance.</w:t></w:r></w:p>',
        f'<w:p><w:r>{rpr_tnr()}<w:t xml:space="preserve">Acknowledgements: We thank the modeling groups participating in CMIP6 for open data access.</w:t></w:r></w:p>',
    ]

    sect = (
        '<w:sectPr>'
        '<w:pgSz w:w="12240" w:h="15840"/>'
        '<w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>'
        '</w:sectPr>'
    )
    return (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<w:document '
        'xmlns:wpc="http://schemas.microsoft.com/office/word/2010/wordprocessingCanvas" '
        'xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" '
        'xmlns:o="urn:schemas-microsoft-com:office:office" '
        'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" '
        'xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" '
        'xmlns:v="urn:schemas-microsoft-com:vml" '
        'xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" '
        'xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" '
        'xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" '
        'xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml" '
        'mc:Ignorable="w14 w15">'
        '<w:body>' + "".join(paras) + sect + "</w:body></w:document>"
    )


def build_styles_xml() -> str:
    return (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
        '<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>'
        '<w:style w:type="paragraph" w:styleId="Title"><w:name w:val="Title"/><w:basedOn w:val="Normal"/><w:rPr><w:b/><w:sz w:val="32"/></w:rPr></w:style>'
        '<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:b/><w:sz w:val="28"/></w:rPr></w:style>'
        '<w:style w:type="character" w:default="1" w:styleId="DefaultParagraphFont"><w:name w:val="Default Paragraph Font"/></w:style>'
        '<w:style w:type="character" w:styleId="CommentReference"><w:name w:val="annotation reference"/><w:basedOn w:val="DefaultParagraphFont"/></w:style>'
        '<w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/><w:tblPr><w:tblBorders>'
        '<w:top w:val="single" w:sz="4" w:space="0" w:color="auto"/>'
        '<w:bottom w:val="single" w:sz="4" w:space="0" w:color="auto"/>'
        '<w:insideH w:val="single" w:sz="4" w:space="0" w:color="auto"/>'
        '</w:tblBorders></w:tblPr></w:style>'
        '</w:styles>'
    )


def build_comments_xml() -> str:
    return (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
        '<w:comment w:id="1" w:author="Reviewer 1" w:date="2026-11-29T09:00:00Z" w:initials="R1">'
        '<w:p><w:r><w:t>Please clarify statistical significance and energy notation.</w:t></w:r></w:p>'
        '</w:comment></w:comments>'
    )


def build_content_types() -> str:
    return (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/>'
        '<Default Extension="png" ContentType="image/png"/>'
        '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
        '<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>'
        '<Override PartName="/word/comments.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml"/>'
        '<Override PartName="/word/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/>'
        '</Types>'
    )


def build_root_rels() -> str:
    return (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>'
        '</Relationships>'
    )


def build_doc_rels() -> str:
    return (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>'
        '<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="comments.xml"/>'
        '<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>'
        '<Relationship Id="rIdImg1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/fig1_old.png"/>'
        '</Relationships>'
    )


def build_settings_xml() -> str:
    return (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
        '<w:defaultTabStop w:val="720"/>'
        '</w:settings>'
    )


def write_fixture_docx(path: str) -> None:
    fig_old = make_png(160, 90, (46, 98, 178, 255))
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("[Content_Types].xml", build_content_types())
        zf.writestr("_rels/.rels", build_root_rels())
        zf.writestr("word/document.xml", build_document_xml())
        zf.writestr("word/_rels/document.xml.rels", build_doc_rels())
        zf.writestr("word/styles.xml", build_styles_xml())
        zf.writestr("word/comments.xml", build_comments_xml())
        zf.writestr("word/settings.xml", build_settings_xml())
        zf.writestr("word/media/fig1_old.png", fig_old)


def main() -> None:
    os.makedirs(OUT_ROOT, exist_ok=True)
    fig_new = make_png(200, 120, (22, 163, 74, 255))
    base_docx = os.path.join(OUT_ROOT, "_base_manuscript_bench.docx")
    write_fixture_docx(base_docx)

    created = []
    for arm in ("a", "b"):
        for task in (1, 2, 3, 4):
            tdir = os.path.join(OUT_ROOT, f"arm_{arm}_task_{task}")
            if os.path.exists(tdir):
                shutil.rmtree(tdir)
            os.makedirs(tdir, exist_ok=True)
            shutil.copy2(base_docx, os.path.join(tdir, "manuscript_bench.docx"))
            with open(os.path.join(tdir, "fig1_new.png"), "wb") as f:
                f.write(fig_new)
            created.append(tdir)
    os.remove(base_docx)
    print(f"Generated {len(created)} isolated benchmark task dirs under {OUT_ROOT}")


if __name__ == "__main__":
    main()
