#!/usr/bin/env python3
"""Builds the two .docx fixtures of the ooxml tests.

  claims.docx                 written by Info-ZIP `zip` (sizes in the local headers), no comments part
  claims-with-comments.docx   written by Python `zipfile` as a stream (data descriptors), with a comments part

Neither file comes from the engine under test, so its zip reader meets bytes
of two other writers. The text is an invented claim set, not a client file.

Run: python3 fixtures/build_fixtures.py   (from packages/patbeam-craft)
"""

import os
import subprocess
import tempfile
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
DECLARATION = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\r\n'
W = 'http://schemas.openxmlformats.org/wordprocessingml/2006/main'
R = 'http://schemas.openxmlformats.org/officeDocument/2006/relationships'
NAMESPACES = (
    f'xmlns:w="{W}" xmlns:r="{R}" '
    'xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" '
    'xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14"'
)
MARA = 'w:author="Mara Keller" w:date="2026-12-01T09:00:00Z"'


def p(para_id, body, ppr=''):
    ids = f' w14:paraId="{para_id}" w14:textId="77777777"' if para_id else ''
    properties = f'<w:pPr>{ppr}</w:pPr>' if ppr else ''
    return f'<w:p{ids} w:rsidR="00A11B22" w:rsidRDefault="00A11B22">{properties}{body}</w:p>'


def t(text, rpr='', attrs=''):
    properties = f'<w:rPr>{rpr}</w:rPr>' if rpr else ''
    space = ' xml:space="preserve"' if text != text.strip() else ''
    return f'<w:r{attrs}>{properties}<w:t{space}>{text}</w:t></w:r>'


def claim(level=0):
    return f'<w:pStyle w:val="ListParagraph"/><w:numPr><w:ilvl w:val="{level}"/><w:numId w:val="1"/></w:numPr><w:jc w:val="both"/>'


def cell(para_id, text, width, span=1, bold=False):
    grid_span = f'<w:gridSpan w:val="{span}"/>' if span > 1 else ''
    return (
        f'<w:tc><w:tcPr><w:tcW w:w="{width}" w:type="dxa"/>{grid_span}</w:tcPr>'
        + p(para_id, t(text, '<w:b/>' if bold else ''))
        + '</w:tc>'
    )


def document(with_comment):
    if with_comment:
        opening = (
            t('A sensor assembly (10) for a ')
            + '<w:commentRangeStart w:id="0"/>'
            + t('wind turbine')
            + '<w:commentRangeEnd w:id="0"/>'
            + '<w:r><w:rPr><w:rStyle w:val="CommentReference"/></w:rPr><w:commentReference w:id="0"/></w:r>'
            + t(', comprising a housing (12), a ')
        )
    else:
        opening = t('A sensor assembly (10) for a wind turbine, comprising a housing (12), a ')

    body = [
        p('0A000001', t('Claims'), '<w:pStyle w:val="Title"/>'),
        p(
            '0A000002',
            '<w:bookmarkStart w:id="0" w:name="claim1"/>'
            + opening
            + t('strain gauge', '<w:i/><w:iCs/>', ' w:rsidRPr="00C33D44"')
            + t(' (14) arranged in the housing (12), and a ')
            + '<w:proofErr w:type="spellStart"/>'
            + t('controller', '<w:b/><w:bCs/>')
            + '<w:proofErr w:type="spellEnd"/>'
            + '<w:r><w:lastRenderedPageBreak/><w:t xml:space="preserve"> (16) configured to read the strain gauge signal and to send it to a remote station.</w:t></w:r>'
            + '<w:bookmarkEnd w:id="0"/>',
            claim(),
        ),
        p(
            '0A000003',
            t('The sensor assembly (10) according to claim 1, wherein the housing (12) is made of an aluminium &amp; steel &quot;alloy&quot; of grade &lt;5&gt;,')
            + '<w:r><w:tab/><w:t>preferably anodised.</w:t><w:br/><w:t>The alloy resists corrosion.</w:t></w:r>',
            claim(),
        ),
        p(
            '0A000004',
            t('Sensoranordnung (10) nach Anspruch 1, dadurch gekennzeichnet, dass das Gehäuse (12) eine Wandstärke von größer als 5 µm und eine Fläche von 20 mm')
            + t('2', '<w:vertAlign w:val="superscript"/>')
            + t(' aufweist – gemessen mit dem Winkel 𝛼.'),
            claim(),
        ),
        p('0A000005', t('The sensor assembly (10) according to claim 1 or 2, further comprising:'), claim()),
        p('0A000006', t('a temperature sensor (18); and'), claim(1)),
        p('0A000007', t('a wireless transmitter (20) coupled to the controller (16).'), claim(1)),
        p(
            '0A000008',
            t('The sensor assembly (10) according to claim 4, operating at 20')
            + '<w:r><w:sym w:font="Symbol" w:char="F0B0"/></w:r>'
            + t('C as described in ')
            + '<w:hyperlink r:id="rId6" w:history="1">'
            + t('EP 1 234 567 A1', '<w:color w:val="0563C1"/><w:u w:val="single"/>')
            + '</w:hyperlink>'
            + t('.'),
            claim(),
        ),
        p(
            '0A000009',
            t('The sensor assembly (10) according to claim 1, wherein the controller (16) is ')
            + f'<w:del w:id="101" {MARA}><w:r><w:delText>programmed</w:delText></w:r></w:del>'
            + f'<w:ins w:id="102" {MARA}><w:r><w:t>configured</w:t></w:r></w:ins>'
            + t(' to sample the signal at 1 kHz.'),
            claim(),
        ),
        '<w:tbl><w:tblPr><w:tblStyle w:val="TableGrid"/><w:tblW w:w="0" w:type="auto"/>'
        '<w:tblLook w:val="04A0" w:firstRow="1" w:lastRow="0" w:firstColumn="1" w:lastColumn="0" w:noHBand="0" w:noVBand="1"/>'
        '</w:tblPr><w:tblGrid><w:gridCol w:w="1696"/><w:gridCol w:w="7320"/></w:tblGrid>'
        + '<w:tr w:rsidR="00A11B22">' + cell('0A00000A', 'Reference signs', 9016, span=2, bold=True) + '</w:tr>'
        + '<w:tr w:rsidR="00A11B22">' + cell('0A00000B', '10', 1696) + cell('0A00000C', 'sensor assembly', 7320) + '</w:tr>'
        + '<w:tr w:rsidR="00A11B22">' + cell('0A00000D', '12', 1696) + cell('0A00000E', 'housing of the sensor assembly', 7320) + '</w:tr>'
        + '</w:tbl>',
        p(
            '0A00000F',
            t('Page ')
            + '<w:r><w:fldChar w:fldCharType="begin"/></w:r>'
            + '<w:r><w:instrText xml:space="preserve"> PAGE </w:instrText></w:r>'
            + '<w:r><w:fldChar w:fldCharType="separate"/></w:r>'
            + t('1', '<w:noProof/>')
            + '<w:r><w:fldChar w:fldCharType="end"/></w:r>'
            + t(' of the claims.'),
        ),
        p(
            '0A000010',
            t('Filed on ')
            + '<w:fldSimple w:instr=" DATE \\@ &quot;d MMMM yyyy&quot; ">' + t('20 December 2026', '<w:noProof/>') + '</w:fldSimple>'
            + t('.'),
        ),
        p(
            '0A000011',
            t('Applicant: ')
            + '<w:sdt><w:sdtPr><w:alias w:val="Applicant"/><w:id w:val="123456"/><w:text/></w:sdtPr><w:sdtContent>'
            + t('Windwerk GmbH')
            + '</w:sdtContent></w:sdt>'
            + t('.'),
        ),
        '<w:sdt><w:sdtPr><w:alias w:val="Reference"/><w:id w:val="123457"/></w:sdtPr><w:sdtContent>'
        + p('0A000012', t('Our reference: P-2026-0042.'))
        + '</w:sdtContent></w:sdt>',
        p(
            '0A000013',
            t('End of the claims section.'),
            '<w:sectPr><w:pgSz w:w="11906" w:h="16838"/>'
            '<w:pgMar w:top="1417" w:right="1417" w:bottom="1134" w:left="1417" w:header="708" w:footer="708" w:gutter="0"/></w:sectPr>',
        ),
        p('', t('Abstract'), '<w:pStyle w:val="Heading1"/>'),
        p('', t('A sensor assembly for a wind turbine has a housing, a strain gauge and a controller.')),
        p('0A000014', '', '<w:spacing w:after="0"/>'),
        '<w:p w14:paraId="0A000015" w14:textId="77777777"/>',
        '<w:sectPr><w:headerReference w:type="default" r:id="rId4"/><w:footerReference w:type="default" r:id="rId5"/>'
        '<w:pgSz w:w="11906" w:h="16838"/>'
        '<w:pgMar w:top="1417" w:right="1417" w:bottom="1134" w:left="1417" w:header="708" w:footer="708" w:gutter="0"/></w:sectPr>',
    ]
    return f'{DECLARATION}<w:document {NAMESPACES}><w:body>{"".join(body)}</w:body></w:document>'


STYLES = (
    f'{DECLARATION}<w:styles xmlns:w="{W}">'
    '<w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial" w:cs="Arial"/><w:sz w:val="22"/><w:lang w:val="en-GB"/></w:rPr></w:rPrDefault>'
    '<w:pPrDefault><w:pPr><w:spacing w:after="160" w:line="259" w:lineRule="auto"/></w:pPr></w:pPrDefault></w:docDefaults>'
    '<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:qFormat/></w:style>'
    '<w:style w:type="character" w:default="1" w:styleId="DefaultParagraphFont"><w:name w:val="Default Paragraph Font"/><w:uiPriority w:val="1"/><w:semiHidden/></w:style>'
    '<w:style w:type="paragraph" w:styleId="Title"><w:name w:val="Title"/><w:basedOn w:val="Normal"/><w:qFormat/><w:pPr><w:jc w:val="center"/></w:pPr><w:rPr><w:b/><w:sz w:val="32"/></w:rPr></w:style>'
    '<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:qFormat/><w:pPr><w:keepNext/><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:b/><w:sz w:val="28"/></w:rPr></w:style>'
    '<w:style w:type="paragraph" w:styleId="ListParagraph"><w:name w:val="List Paragraph"/><w:basedOn w:val="Normal"/><w:qFormat/><w:pPr><w:ind w:left="720"/><w:contextualSpacing/></w:pPr></w:style>'
    '<w:style w:type="paragraph" w:styleId="Header"><w:name w:val="header"/><w:basedOn w:val="Normal"/></w:style>'
    '<w:style w:type="paragraph" w:styleId="Footer"><w:name w:val="footer"/><w:basedOn w:val="Normal"/></w:style>'
    '<w:style w:type="character" w:styleId="CommentReference"><w:name w:val="annotation reference"/><w:basedOn w:val="DefaultParagraphFont"/><w:rPr><w:sz w:val="16"/></w:rPr></w:style>'
    '<w:style w:type="table" w:default="1" w:styleId="TableNormal"><w:name w:val="Normal Table"/><w:semiHidden/><w:tblPr><w:tblInd w:w="0" w:type="dxa"/>'
    '<w:tblCellMar><w:top w:w="0" w:type="dxa"/><w:left w:w="108" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/><w:right w:w="108" w:type="dxa"/></w:tblCellMar></w:tblPr></w:style>'
    '<w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/><w:basedOn w:val="TableNormal"/><w:tblPr><w:tblBorders>'
    '<w:top w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:left w:val="single" w:sz="4" w:space="0" w:color="auto"/>'
    '<w:bottom w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:right w:val="single" w:sz="4" w:space="0" w:color="auto"/>'
    '<w:insideH w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:insideV w:val="single" w:sz="4" w:space="0" w:color="auto"/>'
    '</w:tblBorders></w:tblPr></w:style>'
    '</w:styles>'
)

NUMBERING = (
    f'{DECLARATION}<w:numbering xmlns:w="{W}">'
    '<w:abstractNum w:abstractNumId="0"><w:multiLevelType w:val="multilevel"/>'
    '<w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:lvlJc w:val="left"/><w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr></w:lvl>'
    '<w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="lowerLetter"/><w:lvlText w:val="(%2)"/><w:lvlJc w:val="left"/><w:pPr><w:ind w:left="1440" w:hanging="360"/></w:pPr></w:lvl>'
    '</w:abstractNum><w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num></w:numbering>'
)

SETTINGS = (
    f'{DECLARATION}<w:settings xmlns:w="{W}"><w:zoom w:percent="100"/><w:defaultTabStop w:val="708"/>'
    '<w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/></w:compat>'
    '</w:settings>'
)

HEADER = (
    f'{DECLARATION}<w:hdr xmlns:w="{W}" xmlns:r="{R}"><w:p><w:pPr><w:pStyle w:val="Header"/></w:pPr>'
    '<w:r><w:t>EP 24 123 456.7 – Claims</w:t></w:r></w:p></w:hdr>'
)

FOOTER = (
    f'{DECLARATION}<w:ftr xmlns:w="{W}" xmlns:r="{R}"><w:p><w:pPr><w:pStyle w:val="Footer"/><w:jc w:val="center"/></w:pPr>'
    '<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGE </w:instrText></w:r>'
    '<w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p></w:ftr>'
)

COMMENTS = (
    f'{DECLARATION}<w:comments xmlns:w="{W}">'
    '<w:comment w:id="0" w:author="Mara Keller" w:date="2026-12-01T09:05:00Z" w:initials="MK"><w:p><w:r>'
    '<w:t>Is &quot;wind power plant&quot; the better term here?</w:t></w:r></w:p></w:comment></w:comments>'
)

CORE = (
    f'{DECLARATION}<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" '
    'xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" '
    'xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><dc:title>Claims</dc:title><dc:creator>Mara Keller</dc:creator>'
    '<dcterms:created xsi:type="dcterms:W3CDTF">2026-12-01T08:00:00Z</dcterms:created></cp:coreProperties>'
)

APP = (
    f'{DECLARATION}<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">'
    '<Application>Microsoft Office Word</Application><AppVersion>16.0000</AppVersion></Properties>'
)

ROOT_RELS = (
    f'{DECLARATION}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
    f'<Relationship Id="rId1" Type="{R}/officeDocument" Target="word/document.xml"/>'
    '<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>'
    f'<Relationship Id="rId3" Type="{R}/extended-properties" Target="docProps/app.xml"/>'
    '</Relationships>'
)


def document_rels(with_comment):
    comments = f'<Relationship Id="rId7" Type="{R}/comments" Target="comments.xml"/>' if with_comment else ''
    return (
        f'{DECLARATION}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        f'<Relationship Id="rId1" Type="{R}/styles" Target="styles.xml"/>'
        f'<Relationship Id="rId2" Type="{R}/numbering" Target="numbering.xml"/>'
        f'<Relationship Id="rId3" Type="{R}/settings" Target="settings.xml"/>'
        f'<Relationship Id="rId4" Type="{R}/header" Target="header1.xml"/>'
        f'<Relationship Id="rId5" Type="{R}/footer" Target="footer1.xml"/>'
        f'<Relationship Id="rId6" Type="{R}/hyperlink" Target="https://worldwide.espacenet.com/" TargetMode="External"/>'
        f'{comments}</Relationships>'
    )


def content_types(with_comment):
    word = 'application/vnd.openxmlformats-officedocument.wordprocessingml'
    comments = f'<Override PartName="/word/comments.xml" ContentType="{word}.comments+xml"/>' if with_comment else ''
    return (
        f'{DECLARATION}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/>'
        f'<Override PartName="/word/document.xml" ContentType="{word}.document.main+xml"/>'
        f'<Override PartName="/word/styles.xml" ContentType="{word}.styles+xml"/>'
        f'<Override PartName="/word/numbering.xml" ContentType="{word}.numbering+xml"/>'
        f'<Override PartName="/word/settings.xml" ContentType="{word}.settings+xml"/>'
        f'<Override PartName="/word/header1.xml" ContentType="{word}.header+xml"/>'
        f'<Override PartName="/word/footer1.xml" ContentType="{word}.footer+xml"/>'
        f'{comments}'
        '<Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>'
        '<Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/>'
        '</Types>'
    )


def parts(with_comment):
    found = [
        ('[Content_Types].xml', content_types(with_comment)),
        ('_rels/.rels', ROOT_RELS),
        ('word/document.xml', document(with_comment)),
        ('word/_rels/document.xml.rels', document_rels(with_comment)),
        ('word/styles.xml', STYLES),
        ('word/numbering.xml', NUMBERING),
        ('word/settings.xml', SETTINGS),
        ('word/header1.xml', HEADER),
        ('word/footer1.xml', FOOTER),
    ]
    if with_comment:
        found.append(('word/comments.xml', COMMENTS))
    return found + [('docProps/core.xml', CORE), ('docProps/app.xml', APP)]


class Stream:
    """A file that cannot seek, so that `zipfile` writes data descriptors."""

    def __init__(self, file):
        self.file = file

    def write(self, data):
        return self.file.write(data)

    def flush(self):
        self.file.flush()


def build_with_info_zip(path):
    with tempfile.TemporaryDirectory() as folder:
        names = []
        for name, text in parts(False):
            target = os.path.join(folder, name)
            os.makedirs(os.path.dirname(target), exist_ok=True)
            with open(target, 'wb') as file:
                file.write(text.encode('utf-8'))
            os.utime(target, (1796112000, 1796112000))
            names.append(name)
        if os.path.exists(path):
            os.remove(path)
        subprocess.run(['zip', '-X', '-D', '-q', path, *names], cwd=folder, check=True)


def build_with_python_stream(path):
    with open(path, 'wb') as file:
        with zipfile.ZipFile(Stream(file), 'w', zipfile.ZIP_DEFLATED) as archive:
            for name, text in parts(True):
                info = zipfile.ZipInfo(name, date_time=(2026, 12, 1, 9, 0, 0))
                info.compress_type = zipfile.ZIP_DEFLATED
                archive.writestr(info, text.encode('utf-8'))


build_with_info_zip(os.path.join(HERE, 'claims.docx'))
build_with_python_stream(os.path.join(HERE, 'claims-with-comments.docx'))
print('built claims.docx and claims-with-comments.docx')
