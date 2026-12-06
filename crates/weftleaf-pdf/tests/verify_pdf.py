"""Independent checks for `cargo run --locked -p weftleaf-pdf --example validation`.

Usage: python verify_pdf.py first.pdf second.pdf
Both PDFs must be generated independently with the same fonts. Missing readers,
malformed fonts, extraction differences, and render warnings fail the check.
Use --self-test to exercise the verifier's rejection paths without a PDF.
"""

import argparse
from io import BytesIO
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest

import fitz
from fontTools.pens.recordingPen import DecomposingRecordingPen
from fontTools.ttLib import TTFont
from fontTools.ttLib.sfnt import calcChecksum
from pypdf import PdfReader


ICONS = (
    "Abstract Tip Note Success Question Warning Danger Example Quote Aliases Tag "
    "PropertyText PropertyList Copy Check ExternalLink ChevronDown ChevronRight "
    "Code Image Diagram ZoomIn ZoomOut"
).split()
WEIGHT_TEXT = "Hamburgefontsiv 012345"
PAGE_TEXT = [
    [
        "PDF validation", "中文粗体验证", "𝐀𝑥 ℝ ∫", "é e\u0301 ffi q\u0301",
        WEIGHT_TEXT, WEIGHT_TEXT, "External link", "Go to icons", "第1页，共2页",
    ],
    ["内置图标", *ICONS, "Back to text", "第2页，共2页"],
]


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def check_text(actual, expected, reader):
    for text in expected:
        require(text in actual, f"{reader} lost exact text {text!r}: {actual!r}")
    require(
        " ".join(actual.split()) == " ".join(" ".join(expected).split()),
        f"{reader} changed text order, duplicated a cluster, or added text: {actual!r}",
    )


def unicode_map(stream):
    """Read the bfchar/bfrange forms used for a two-byte Identity-H font."""
    result = {}
    for block in re.findall(rb"beginbfchar(.*?)endbfchar", stream, re.S):
        for cid, value in re.findall(rb"<([0-9a-fA-F]+)>\s*<([0-9a-fA-F]*)>", block):
            result[int(cid, 16)] = bytes.fromhex(value.decode()).decode("utf-16-be")
    for block in re.findall(rb"beginbfrange(.*?)endbfrange", stream, re.S):
        for first, last, target in re.findall(
            rb"<([0-9a-fA-F]+)>\s*<([0-9a-fA-F]+)>\s*(\[.*?\]|<[0-9a-fA-F]+>)",
            block, re.S,
        ):
            start, end = int(first, 16), int(last, 16)
            values = re.findall(rb"<([0-9a-fA-F]+)>", target)
            if target.startswith(b"["):
                require(len(values) == end - start + 1, "invalid ToUnicode range")
            else:
                value = values[0]
                values = [
                    f"{int(value, 16) + offset:0{len(value)}x}".encode()
                    for offset in range(end - start + 1)
                ]
            for cid, value in zip(range(start, end + 1), values):
                result[cid] = bytes.fromhex(value.decode()).decode("utf-16-be")
    require(result, "empty or unsupported ToUnicode CMap")
    return result


def glyph_id(descendant, cid):
    mapping = descendant.get("/CIDToGIDMap", "/Identity")
    if mapping == "/Identity":
        return cid
    data = mapping.get_object().get_data()
    require(len(data) % 2 == 0 and 2 * cid + 2 <= len(data), "truncated CIDToGIDMap")
    return int.from_bytes(data[2 * cid:2 * cid + 2], "big")


def outline(font, gid):
    glyphs = font.getGlyphSet()
    pen = DecomposingRecordingPen(glyphs)
    glyphs[font.getGlyphName(gid)].draw(pen)
    require(pen.value, f"glyph {gid} has no outline")
    return pen.value


def check_weights(outlines):
    require(len(outlines) == 2, f"expected two embedded Cascadia instances, got {len(outlines)}")
    require(outlines[0] != outlines[1], "Cascadia 400 and 700 embed the same H outline")


def check_fonts(reader):
    seen = set()
    casc_outlines = []
    casc_weights = []
    families = set()
    mapped_strings = set()
    aliases_checked = False
    total_bytes = 0
    for page in reader.pages:
        for reference in page["/Resources"]["/Font"].values():
            font_object = reference.get_object()
            identity = (reference.idnum, reference.generation)
            if identity in seen:
                continue
            seen.add(identity)
            name = str(font_object["/BaseFont"])
            require(re.match(r"^/[A-Z]{6}\+", name), f"missing subset prefix: {name}")
            require(font_object["/Subtype"] == "/Type0", f"unexpected font type: {name}")
            mapping = unicode_map(font_object["/ToUnicode"].get_data())
            mapped_strings.update(mapping.values())
            descendant = font_object["/DescendantFonts"][0].get_object()
            descriptor = descendant["/FontDescriptor"]
            require("/FontFile2" in descriptor, f"missing embedded TrueType font: {name}")
            data = descriptor["/FontFile2"].get_data()
            total_bytes += len(data)
            require(len(data) < 512 * 1024, f"font was not meaningfully subset: {name} ({len(data)} bytes)")
            require(calcChecksum(data) == 0xB1B0AFBA, f"bad sfnt checksum: {name}")
            with TTFont(BytesIO(data), lazy=False, checkChecksums=2) as font:
                font.ensureDecompiled(recurse=True)
                require("glyf" in font and "loca" in font, f"missing TrueType outlines: {name}")
                count = font["maxp"].numGlyphs
                require(1 < count < 512, f"unexpected subset glyph count: {name} ({count})")
                for tag, entry in font.reader.tables.items():
                    table = font.reader[tag]
                    if tag == "head":
                        table = table[:8] + b"\0" * 4 + table[12:]
                    require(calcChecksum(table) == entry.checkSum, f"bad {tag} checksum: {name}")
                for cid, text in mapping.items():
                    gid = glyph_id(descendant, cid)
                    require(0 <= gid < count, f"CID {cid} refers outside {name}")
                    if text.strip():
                        require(gid != 0, f"{text!r} maps to .notdef in {name}")
                        outline(font, gid)
                family = font["name"].getDebugName(1) or name
                families.add(family)
                if family == "Calibri":
                    aliases = [
                        [cid for cid, text in mapping.items() if text == spelling]
                        for spelling in ("é", "e\u0301")
                    ]
                    require(all(len(cids) == 1 for cids in aliases), "missing unique Calibri Unicode aliases")
                    composed, decomposed = aliases[0][0], aliases[1][0]
                    require(composed != decomposed, "Unicode aliases must use distinct CIDs")
                    require(
                        glyph_id(descendant, composed) == glyph_id(descendant, decomposed),
                        "precomposed and decomposed e + acute must share the same subset GID",
                    )
                    aliases_checked = True
                if "Cascadia" in family or "Cascadia" in name:
                    require(family == "Cascadia Mono", f"wrong variable font family: {family}")
                    require("fvar" not in font, "Cascadia subset still contains an uninstantiated variable font")
                    gids = [glyph_id(descendant, cid) for cid, text in mapping.items() if text == "H"]
                    require(len(gids) == 1, f"cannot identify H in {name}")
                    casc_outlines.append(outline(font, gids[0]))
                    casc_weights.append(font["OS/2"].usWeightClass)
                if "YaHei" in family or "YaHei" in name:
                    require(font["OS/2"].usWeightClass >= 700, "CJK font is not bold")
            print(f"  {name}: {len(data)} bytes, {count} glyphs")
    check_weights(casc_outlines)
    require(aliases_checked, "Calibri CID alias validation was not exercised")
    require(sorted(casc_weights) == [400, 700], f"wrong Cascadia weights: {casc_weights}")
    require(any("YaHei" in family for family in families), "missing embedded Microsoft YaHei")
    require(any("Cambria Math" in family for family in families), "missing embedded Cambria Math")
    require("ffi" in mapped_strings, "fixture did not exercise a ligature's multi-character ToUnicode mapping")
    require("e\u0301" in mapped_strings, "fixture did not preserve the decomposed e + acute cluster")
    require(total_bytes < 1024 * 1024, f"total embedded subsets too large: {total_bytes}")
    return len(seen), total_bytes


def check_clusters(reader):
    fonts = reader.pages[0]["/Resources"]["/Font"]
    mappings = {name: unicode_map(font.get_object()["/ToUnicode"].get_data()) for name, font in fonts.items()}
    shown = []
    cluster_codes = None
    q_codes = []
    weight_fonts = []
    current_font = None
    for operands, operator in reader.pages[0].get_contents().operations:
        if operator == b"Tf":
            current_font = operands[0]
        elif operator == b"BDC" and operands[1].get("/ActualText") == "q\u0301":
            cluster_codes = []
        elif operator == b"Tj":
            data = operands[0].original_bytes
            require(len(data) % 2 == 0, "odd-length Identity-H character code")
            for offset in range(0, len(data), 2):
                text = mappings[current_font][int.from_bytes(data[offset:offset + 2], "big")]
                shown.append(text)
                if text == "H":
                    weight_fonts.append(current_font)
                if cluster_codes is not None:
                    cluster_codes.append(text)
        elif operator == b"EMC" and cluster_codes is not None:
            q_codes.append(cluster_codes)
            cluster_codes = None
    require(shown.count("ffi") == 1, "ffi must be painted as exactly one ligature code")
    require(shown.count("é") == 1, "precomposed e + acute must be painted exactly once")
    require(shown.count("e\u0301") == 1, "decomposed e + acute must be one shaped code")
    require(q_codes == [["q", "\u0301"]], f"expected two glyph codes for q + acute: {q_codes!r}")
    require(len(weight_fonts) == 2 and len(set(weight_fonts)) == 2, "weight samples must paint two different font instances")
    require(all("CascadiaMono" in fonts[name]["/BaseFont"] for name in weight_fonts), "weight samples did not paint Cascadia Mono")


def check_navigation(reader, document):
    expected = [(1, "验证", 1), (2, "内置图标", 2), (3, "最后一行", 2)]
    require([tuple(item) for item in document.get_toc()] == expected, "bookmark hierarchy or page changed")
    for item, (page, y) in zip(document.get_toc(simple=False), [(0, 0), (1, 60), (1, 435)]):
        destination = item[3]
        require(destination["kind"] == fitz.LINK_GOTO and destination["page"] == page, "MuPDF cannot resolve bookmark destination")
        require(abs(destination["to"].x) < 0.01 and abs(destination["to"].y - y) < 0.01, "wrong MuPDF bookmark coordinates")
    outlines = reader.outline
    require(len(outlines) == 2 and len(outlines[1]) == 2 and len(outlines[1][1]) == 1, "wrong nested outline structure")
    for item, (title, page, top) in zip(
        [outlines[0], outlines[1][0], outlines[1][1][0]],
        [("验证", 0, 750), ("内置图标", 1, 690), ("最后一行", 1, 315)],
    ):
        require(item.title == title and reader.get_destination_page_number(item) == page, "wrong outline destination")
        require(item.typ == "/XYZ" and abs(float(item.top) - top) < 0.01, "wrong outline Y destination")
    links = [page.get_links() for page in document]
    require([len(items) for items in links] == [2, 1], "wrong number of links")
    external = [item for item in links[0] if item["kind"] == fitz.LINK_URI]
    require(len(external) == 1 and external[0]["uri"] == "https://example.com/weftleaf-pdf", "wrong URI link")
    internal = [item for item in links[0] if item["kind"] == fitz.LINK_GOTO]
    require(len(internal) == 1, "missing forward link")
    for item, rectangle in [
        (external[0], (30, 405, 210, 427.5)),
        (internal[0], (30, 438.75, 210, 461.25)),
        (links[1][0], (30, 637.5, 165, 660)),
    ]:
        require(all(abs(a - b) < 0.01 for a, b in zip(item["from"], rectangle)), "wrong link rectangle")
    for item, page, y in [(internal[0], 1, 60), (links[1][0], 0, 82.5)]:
        require(item["kind"] == fitz.LINK_GOTO and item["page"] == page, "wrong MuPDF internal link page")
        require(abs(item["to"].x) < 0.01 and abs(item["to"].y - y) < 0.01, "wrong MuPDF internal link coordinates")
    annotations = [[item.get_object() for item in page["/Annots"]] for page in reader.pages]
    for item, target, top in [(annotations[0][1], 1, 690), (annotations[1][0], 0, 667.5)]:
        require(item["/Subtype"] == "/Link", "wrong annotation type")
        destination = item["/Dest"]
        require(destination[0] == reader.pages[target].indirect_reference, "wrong internal destination page")
        require(destination[1] == "/XYZ" and float(destination[2]) == 0, "internal destination must align left")
        require(abs(float(destination[3]) - top) < 0.01, "wrong internal destination Y")


def check_images(reader):
    images = [
        item.get_object() for item in reader.pages[0]["/Resources"]["/XObject"].values()
        if item.get_object().get("/Subtype") == "/Image"
    ]
    rgba = [item for item in images if "/SMask" in item]
    jpeg = [item for item in images if item.get("/Filter") == "/DCTDecode"]
    require(len(rgba) == 1 and len(jpeg) == 1, "expected one RGBA image and one JPEG")
    require(rgba[0]["/SMask"].get_data() == bytes([0, 128, 255]), "wrong alpha mask bytes")
    require(rgba[0].get_data() == bytes([255, 0, 0] * 3), "wrong RGB image bytes")
    require((jpeg[0]["/Width"], jpeg[0]["/Height"]) == (3, 2), "wrong JPEG dimensions")
    operations = reader.pages[0].get_contents().operations
    require(any(operator in (b"W", b"W*") for _, operator in operations), "missing clip operator")
    states = reader.pages[0]["/Resources"]["/ExtGState"].values()
    require(any(abs(float(state.get_object().get("/ca", 1)) - 0.5) < 0.001 for state in states), "missing fill alpha")


def check_pixels(pixmap, engine):
    require((pixmap.width, pixmap.height, pixmap.n) == (800, 1000, 3), f"{engine}: wrong render dimensions")
    for x, y, expected in [
        (60, 420, (0, 0, 255)), (100, 420, (128, 0, 127)), (140, 420, (255, 0, 0)),
        (260, 420, (0, 160, 0)), (420, 400, (255, 128, 128)),
        (490, 400, (255, 255, 255)), (420, 450, (255, 255, 255)),
        (560, 420, (0, 255, 0)),
    ]:
        actual = pixmap.pixel(x, y)
        require(all(abs(a - b) <= 4 for a, b in zip(actual, expected)), f"{engine}: pixel {(x, y)} is {actual}, expected {expected}")


def check_icons(pixmap, engine):
    masks = []
    for index, name in enumerate(ICONS):
        x, y = 40 + index % 6 * 120, 100 + index // 6 * 160
        mask = bytes(
            min(pixmap.pixel(px, py)) < 220
            for py in range(y, y + 48) for px in range(x, x + 48)
        )
        require(sum(mask) > 40, f"{engine}: {name} is blank or nearly blank")
        require(mask not in masks, f"{engine}: {name} duplicates another icon")
        masks.append(mask)
    # The Note icon has a 12%-opaque circle fill and an opaque currentColor stroke.
    for point, expected in [((296, 124), (227, 231, 237)), ((321, 124), (26, 51, 102))]:
        actual = pixmap.pixel(*point)
        require(all(abs(a - b) <= 4 for a, b in zip(actual, expected)), f"{engine}: SVG fill opacity/currentColor is wrong at {point}: {actual}")


def verify(first, second):
    require(first.resolve() != second.resolve(), "provide two independently generated PDFs")
    require(first.read_bytes() == second.read_bytes(), "independent PDF generations differ byte-for-byte")
    reader = PdfReader(first, strict=True)
    require(len(reader.pages) == 2, "expected exactly two pages")
    require(reader.metadata.title == "Weftleaf PDF validation", "wrong metadata title")
    require(reader.metadata.author == "Weftleaf", "wrong metadata author")
    fitz.TOOLS.mupdf_warnings(reset=True)
    with fitz.open(first) as document:
        require(not document.is_repaired, "MuPDF had to repair the PDF")
        for index, (page, expected) in enumerate(zip(document, PAGE_TEXT)):
            require(tuple(page.rect) == (0, 0, 600, 750), "wrong page size or unit conversion")
            check_text(page.get_text(sort=False), expected, f"PyMuPDF page {index + 1}")
            check_text(reader.pages[index].extract_text(), expected, f"pypdf page {index + 1}")
        font_count, font_bytes = check_fonts(reader)
        check_clusters(reader)
        check_navigation(reader, document)
        check_images(reader)
        check_pixels(document[0].get_pixmap(dpi=96, alpha=False), "MuPDF")
        check_icons(document[1].get_pixmap(dpi=96, alpha=False), "MuPDF")
        warnings = fitz.TOOLS.mupdf_warnings(reset=True)
        require(not warnings, f"MuPDF reported warnings: {warnings}")
    for tool in ("pdfinfo", "pdftotext", "pdftoppm"):
        require(shutil.which(tool), f"required Poppler tool is missing: {tool}")
    with tempfile.TemporaryDirectory(prefix="weftleaf-pdf-verify-") as directory:
        output = Path(directory)
        commands = [
            ["pdfinfo", str(first)],
            ["pdftotext", "-enc", "UTF-8", str(first), str(output / "text.txt")],
            ["pdftoppm", "-r", "96", "-png", str(first), str(output / "page")],
        ]
        for command in commands:
            result = subprocess.run(command, capture_output=True, check=True)
            require(not result.stderr.strip(), f"{command[0]} reported warnings: {result.stderr!r}")
        pages = (output / "text.txt").read_text(encoding="utf-8").split("\f")
        require(len(pages) == 3 and not pages[-1].strip(), "Poppler returned the wrong number of pages")
        for index, expected in enumerate(PAGE_TEXT):
            check_text(pages[index], expected, f"Poppler page {index + 1}")
        check_pixels(fitz.Pixmap(str(output / "page-1.png")), "Poppler")
        check_icons(fitz.Pixmap(str(output / "page-2.png")), "Poppler")
    print(f"PASS: two deterministic pages, exact text in three readers, {font_count} valid subsets ({font_bytes} bytes), navigation, images, clipping, and 23 icons in two renderers")


class VerifierTests(unittest.TestCase):
    def test_exact_clusters(self):
        expected = ["é e\u0301 ffi q\u0301"]
        check_text("é e\u0301 ffi q\u0301\n", expected, "self-test")
        for broken in ["é é ffi q\u0301", "é e\u0301 ﬃ q\u0301", "é e\u0301 ffi q\u0301\u0301"]:
            with self.assertRaises(AssertionError):
                check_text(broken, expected, "self-test")

    def test_identical_weight_outlines_fail(self):
        outline_a = [("moveTo", ((1, 2),)), ("lineTo", ((3, 4),))]
        with self.assertRaises(AssertionError):
            check_weights([outline_a, outline_a.copy()])
        with self.assertRaises(AssertionError):
            check_weights([])
        check_weights([outline_a, [("moveTo", ((2, 3),))]])

    def test_unicode_clusters_and_ranges(self):
        mapping = unicode_map(
            b"3 beginbfchar <0001> <00650301> <0002> <006600660069> <0003> <d835df3c> endbfchar "
            b"2 beginbfrange <0004> <0005> <0041> <0006> <0007> [<0071> <0301>] endbfrange"
        )
        self.assertEqual(mapping, {1: "e\u0301", 2: "ffi", 3: "𝜼", 4: "A", 5: "B", 6: "q", 7: "\u0301"})

    def test_empty_render_fails(self):
        blank = fitz.Pixmap(fitz.csRGB, fitz.IRect(0, 0, 800, 1000), False)
        blank.clear_with(255)
        with self.assertRaises(AssertionError):
            check_pixels(blank, "self-test")
        with self.assertRaises(AssertionError):
            check_icons(blank, "self-test")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pdf", type=Path, nargs="?")
    parser.add_argument("repeat", type=Path, nargs="?")
    parser.add_argument("--self-test", action="store_true")
    arguments = parser.parse_args()
    if arguments.self_test:
        unittest.main(argv=[__file__])
    else:
        if arguments.pdf is None or arguments.repeat is None:
            parser.error("provide two independently generated PDFs, or --self-test")
        verify(arguments.pdf, arguments.repeat)
