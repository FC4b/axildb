"""Writes the Office and PDF files here. Every fact in them is made up.
    pip install python-docx openpyxl python-pptx xlwt odfpy reportlab pypdf pillow && python make.py"""
import datetime, os, zipfile
os.chdir(os.path.dirname(os.path.abspath(__file__)))
import docx, docx.oxml.ns, openpyxl, pptx
from pptx.util import Inches

d = docx.Document(); d.core_properties.title = 'Harbor report'
d.add_heading('Harbor report', 0); d.add_heading('Cranes', 1)
d.add_paragraph('Crane seven lifts 41 tons since the repair.')
d.add_paragraph('Open the north gate first.', style='List Bullet'); d.add_paragraph('Then call Mirela.', style='List Bullet')
d.add_heading('Fees', 2); t = d.add_table(rows=1, cols=3)
for c, x in zip(t.rows[0].cells, ('Berth', 'Ship', 'Fee')): c.text = x
for r in (('B1', 'Aurora', '1,250'), ('B2', 'Kormoran', '980')):
    for c, x in zip(t.add_row().cells, r): c.text = x
t = d.add_table(rows=3, cols=3); q = docx.oxml.OxmlElement('w:tblCaption'); q.set(docx.oxml.ns.qn('w:val'), 'Crews of the quays'); t._tbl.tblPr.append(q)
for r, x in enumerate((('Quay', 'Shift', 'Crew'), ('North', 'Early', '4'), ('', 'Late', '6'))):
    for c, y in zip(t.rows[r].cells, x): c.text = y
t.cell(1, 0).merge(t.cell(2, 0)).text = 'North'
d.add_heading('ภาษาไทย', 1); d.add_paragraph('ท่าเรือเปิดเวลาเจ็ดโมงเช้า'); d.add_paragraph('Der Hafenmeister heißt Jörg Brandt.')
d.sections[0].header.paragraphs[0].text = 'Confidential draft'; d.save('harbor.docx')

p = pptx.Presentation(); s = p.slides.add_slide(p.slide_layouts[1]); s.shapes.title.text = 'Budget 2027'
s.placeholders[1].text = 'Travel gets 14,000 euros'; s.notes_slide.notes_text_frame.text = 'Mention the train discount.'
s = p.slides.add_slide(p.slide_layouts[5]); s.shapes.title.text = '売上'
g = s.shapes.add_table(2, 2, Inches(1), Inches(2), Inches(4), Inches(1)).table
for (r, c), x in {(0, 0): '地域', (0, 1): '金額', (1, 0): '大阪', (1, 1): '3200'}.items(): g.cell(r, c).text = x
p.save('budget.pptx')

w = openpyxl.Workbook(); a = w.active; a.title = 'Sales'
a.append(['Date', 'City', 'Units', 'Price', 'Share', 'Paid'])
for i, (c, u, pr, sh, paid) in enumerate([('Lyon', 12, 19.5, .25, True), ('Osaka', 7, 1200, .5, False), ('Łódź', 31, 4.25, .25, True)]):
    a.append([datetime.date(2026, 3, 14+i), c, u, pr, sh, paid])
for r in range(2, 5): a.cell(r, 1).number_format = 'yyyy-mm-dd'; a.cell(r, 4).number_format = '#,##0.00'; a.cell(r, 5).number_format = '0%'
b = w.create_sheet('Staff'); b['B2'] = 'Name'; b['C2'] = 'Room'; b['B3'] = 'Mirela'; b['C3'] = 204; w.save('sales.xlsx')

import xlwt
w = xlwt.Workbook(); a = w.add_sheet('Tolls'); day = xlwt.easyxf(num_format_str='yyyy-mm-dd')
for c, x in enumerate(('Gate', 'Since', 'Toll')): a.write(2, c, x)
a.write(3, 0, 'Süd'); a.write(3, 1, datetime.date(1999, 5, 4), day); a.write(3, 2, 7.5); w.save('tolls.xls')

# Hours as Excel has them: parts of a day, and more than one day for `26:00`.
hours = (('Early', 8.5, 7.5), ('Late', 14.25, 8.25), ('Week', 9, 26))
w = openpyxl.Workbook(); a = w.active; a.title = 'Hours'; a.append(['Shift', 'Start', 'Worked', 'Day'])
for r, (x, start, worked) in enumerate(hours, 2):
    a.append([x, start/24, worked/24, datetime.datetime(2026, 3, r, 8, 30)])
    a.cell(r, 2).number_format = 'h:mm'; a.cell(r, 3).number_format = '[h]:mm'; a.cell(r, 4).number_format = 'yyyy-mm-dd h:mm'
w.save('hours.xlsx')
# Numbers that are a little off as parts of one or of a day: 0.07 * 100 is 7.000000000000001. And a number that is a text.
w = openpyxl.Workbook(); a = w.active; a.title = 'Parts'; a.append(['Name', 'Share', 'Start', 'Boats', 'Depth', 'Sold'])
for r, (x, share, seconds, boats) in enumerate((('Kiel', 0.07, 30000, 5), ('Lund', 0.29, 36000, '7')), 2):
    a.append([x, share, seconds/86400, boats, share*10, 1500000 if r == 2 else 400]); a.cell(r, 5).number_format = '# ??/??'; a.cell(r, 6).number_format = '0.0,,"M"'; a.cell(r, 2).number_format = '0%'; a.cell(r, 3).number_format = 'h:mm'
w.save('parts.xlsx')
w = openpyxl.Workbook(); a = w.active; a.title = 'Fees'
for r in (('Quay', 'Ships', 'Fee', 'Paid'), ('North', 3, 10, '=B2*C2'), ('South', 4, 20, '=B3*C3')): a.append(r)
w.save('formulas.xlsx')
w = xlwt.Workbook(); a = w.add_sheet('Hours')
for c, x in enumerate(('Shift', 'Start', 'Worked')): a.write(0, c, x)
for r, (x, start, worked) in enumerate(hours, 1):
    a.write(r, 0, x); a.write(r, 1, start/24, xlwt.easyxf(num_format_str='h:mm')); a.write(r, 2, worked/24, xlwt.easyxf(num_format_str='[h]:mm:ss'))
w.save('hours.xls')

from odf import draw, office, presentation, style, table, text
from odf.opendocument import OpenDocumentPresentation, OpenDocumentSpreadsheet, OpenDocumentText
P = lambda x, **k: text.P(text=x, **k)
def row(*cells, **k):
    r = table.TableRow(**k)
    for x in cells:
        c = table.TableCell(numbercolumnsrepeated=x) if isinstance(x, int) else table.TableCell()
        if isinstance(x, str): c.addElement(P(x))
        r.addElement(c)
    return r
d = OpenDocumentText(); d.meta.addElement(__import__('odf.dc', fromlist=['Title']).Title(text='Mill & weir'))
d.text.addElement(text.H(outlinelevel=1, text='The mill'))
p = P('The wheel turns '); p.addElement(text.S(c=2)); p.addText('nine times a minute.'); n = text.Note(noteclass='footnote'); n.addElement(text.NoteCitation(text='1'))
b = text.NoteBody(); b.addElement(P('Measured in May.')); n.addElement(b); p.addElement(n); d.text.addElement(p)
l = text.List()
for x, inner in (('Oil the axle', 'every week'), ('Clean the grate', None)):
    i = text.ListItem(); i.addElement(P(x)); l.addElement(i)
    if inner: j = text.List(); k = text.ListItem(); k.addElement(P(inner)); j.addElement(k); i.addElement(j)
d.text.addElement(l); g = table.Table(name='T'); g.addElement(row('Part', 'Age')); g.addElement(row('Axle', '12')); d.text.addElement(g); d.save('mill.odt')

d = OpenDocumentSpreadsheet(); g = table.Table(name='Wasser')
for r in (row('Tag', 'Pegel'), row('2026-05-04', 2, '1,75 m'), row(4, numberrowsrepeated=3), row('gleich', numberrowsrepeated=2)): g.addElement(r)
d.spreadsheet.addElement(g); d.save('weir.ods')

d = OpenDocumentPresentation(); layout = style.PageLayout(name='L'); d.automaticstyles.addElement(layout)
m = style.MasterPage(name='M', pagelayoutname=layout); d.masterstyles.addElement(m)
for head, body, note in (('Weir plan', 'Raise the gate by 20 cm', 'Ask Tomas first.'), ('Kosten', '4.100 Euro', None)):
    s = draw.Page(masterpagename=m); d.presentation.addElement(s)
    for x, kind in ((head, 'title'), (body, 'outline')):
        f = draw.Frame(width='10cm', height='2cm', x='1cm', y='1cm'); f.setAttribute('class', kind) if False else f.setAttrNS('urn:oasis:names:tc:opendocument:xmlns:presentation:1.0', 'class', kind)
        b = draw.TextBox(); b.addElement(P(x)); f.addElement(b); s.addElement(f)
    if note: n = presentation.Notes(); f = draw.Frame(width='9cm', height='2cm', x='1cm', y='1cm'); b = draw.TextBox(); b.addElement(P(note)); f.addElement(b); n.addElement(f); s.addElement(n)
d.save('weir-plan.odp')

import io
from PIL import Image, ImageDraw
from pypdf import PdfReader, PdfWriter
from reportlab.lib.utils import ImageReader
from reportlab.pdfbase import pdfmetrics
from reportlab.pdfbase.cidfonts import UnicodeCIDFont
from reportlab.pdfgen import canvas
pdfmetrics.registerFont(UnicodeCIDFont('HeiseiMin-W3'))
c = canvas.Canvas('tides.pdf', invariant=1); PAGES = 5
# Cells that cover others: `text, rows, columns` at each place.
cells = {(0, 0): ('Quay', 2, 1), (0, 1): ('Berth', 2, 1), (0, 2): (2025, 1, 2), (0, 4): (2026, 1, 2)}
cells |= {(1, c): (x, 1, 1) for c, x in enumerate(('Ships', 'Fee') * 2, 2)}
for r, own in enumerate((('North', 'B1', 3, 500, 5, 700), (None, 'B2', 4, None, 6, 80), ('South', 'B3', 5, 60, 7, 90), (None, 'B4', 6, 70, 8, 100)), 2):
    cells |= {(r, c): (x, 2 if x in ('North', 'South', 500) else 1, 1) for c, x in enumerate(own) if x}
w = openpyxl.Workbook(); a = w.active; a.title = 'Berths'; b = xlwt.Workbook(); old = b.add_sheet('Berths')
d = docx.Document(); t = d.add_table(rows=6, cols=6)
for (r, c), (x, high, wide) in cells.items():
    a.cell(r+1, c+1, x); a.merge_cells(start_row=r+1, end_row=r+high, start_column=c+1, end_column=c+wide)
    old.write_merge(r, r+high-1, c, c+wide-1, x)
    t.cell(r, c).merge(t.cell(r+high-1, c+wide-1)).text = str(x)
w.save('berths.xlsx'); b.save('berths.xls'); d.save('berths.docx')
d = OpenDocumentSpreadsheet(); a = table.Table(name='Berths')
for r in range(6):
    own = table.TableRow(); a.addElement(own); c = 0
    while c < 6:
        x, high, wide = cells.get((r, c), (None, 1, 1)); c += wide
        if x is None: own.addElement(table.CoveredTableCell()); continue
        k = dict(valuetype='float', value=x) if isinstance(x, int) else dict(valuetype='string')
        e = table.TableCell(numberrowsspanned=high, numbercolumnsspanned=wide, **k); e.addElement(P(str(x))); own.addElement(e)
        if wide > 1: own.addElement(table.CoveredTableCell(numbercolumnsrepeated=wide-1))
d.spreadsheet.addElement(a); d.save('berths.ods')

def page(n, lines, font='Helvetica'):
    c.setFont('Helvetica', 9); c.drawString(72, 800, 'Tide report 2026'); c.drawString(280, 30, f'{n + 10} of {PAGES + 10}')
    c.setFont(font, 11)
    for i, line in enumerate(lines): c.drawString(72, 740 - 16 * i, line)
page(1, ['Spring tide', 'The highest water at Port Elna was 6.4 metres on 21 March.', 'The harbour master closed the low quay for two days and', 'moved nine boats to the inner basin.']); c.showPage()
page(2, ['Repairs of the low quay'])
for r, row in enumerate((('Work', 'Firm', 'Cost'), ('Pumps', 'Odile Marine', '18,400'), ('Lamps', 'Brandt', '2,150'))):
    for k, x in enumerate(row):
        c.rect(72 + 130 * k, 690 - 20 * r, 130, 20); c.drawString(76 + 130 * k, 696 - 20 * r, x)
c.showPage()
i = Image.new('L', (1240, 1754), 255); ImageDraw.Draw(i).text((200, 300), 'Signed by the mayor', fill=0, font_size=60)
c.drawImage(ImageReader(i), 0, 0, 595, 842); page(3, []); c.showPage()
page(4, ['港は毎朝七時に開きます。'], 'HeiseiMin-W3'); c.showPage()
page(5, ['Neap tide', 'The lowest water was 0.3 metres on 12 Septem-', 'ber. Boats of the north-', 'west pier lay dry.']); c.save()
for name, password, how in (('tides-no-printing.pdf', '', 'RC4-128'), ('tides-locked.pdf', 'open sesame', 'AES-256')):
    w = PdfWriter(clone_from=PdfReader('tides.pdf')); w.encrypt(password, 'owner', algorithm=how); w.write(name)

# A mark on every page, a map beside the text, a picture's text laid over it, and an icon.
def drawn(words, wide, high):
    i = Image.new('L', (wide, high), 230); ImageDraw.Draw(i).text((20, 20), words, fill=0, font_size=40); return ImageReader(i)
c = canvas.Canvas('pier-map.pdf', invariant=1); PAGES = 4
mark, chart, sheet, icon = drawn('Port Elna', 300, 100), drawn('Depth at the pier: 7 metres', 700, 400), drawn('Rules of the pier', 1240, 1754), drawn('i', 60, 60)
for n, lines in enumerate((['The pier has three berths. The map shows the depth at each of them,', 'and the way from the gate to the crane.'],
                           ['No boat may lie at the pier for more than two days.', 'The harbour master can allow a third day in bad weather.'],
                           [], ['Ask at the gate for the key of the crane.', 'It is open from seven in the morning until eight at night.']), 1):
    if n == 3:
        c.drawImage(sheet, 0, 0, 595, 842); t = c.beginText(72, 700); t.setTextRenderMode(3); t.setFont('Helvetica', 11)
        for line in ('Rules of the pier', 'Nobody may swim or fish within fifty metres of the pier.', 'Dogs must be kept on a lead, also at night and in winter.'): t.textLine(line)
        c.drawText(t)
    else:
        c.drawImage(mark, 400, 770, 150, 50); page(n, lines)
        if n == 1: c.drawImage(chart, 72, 400, 350, 200)
        if n == 4: c.drawImage(icon, 72, 500, 30, 30)
    c.showPage()
c.save()

# Numbers whose zeros in front are a format, and amounts in millions of which one is another number.
w = openpyxl.Workbook(); a = w.active; a.title = 'Codes'
for r, (city, code, zero, bill, fee) in enumerate((('Kiel', 1067, '00000', 7, 5), ('Lund', 1067, 'General', 8, 3), ('Nice', 80331, '00000', 1234, 2)), 2):
    for c, x in enumerate((city, code, bill, fee), 1): a.cell(r, c, x)
    a.cell(r, 2).number_format = zero; a.cell(r, 3).number_format = '"A-"0000'
for c, x in enumerate(('City', 'Zip', 'Bill', 'Units'), 1): a.cell(1, c, x)
for title, own, x in (('Half', '"$"0.0"M"', 0.5), ('None', '"$"0.0,,"M"', 0), ('Word', '"EUR "0.0"M"', 1.5)):
    a = w.create_sheet(title); a.append(('City', 'Sold')); a.append(('Kiel', 2.5e6)); a.append(('Lund', x)); a.append(('Nice', 1e6))
    for r in (2, 4): a.cell(r, 2).number_format = '"$"0.0,,"M"' if title != 'Word' else '"EUR "0.0"M"'; a.cell(r, 2).value = a.cell(r, 2).value if title != 'Word' else r + 0.5
    a.cell(3, 2).number_format = own
    if title == 'Word': a.append(('Oslo', '5 pending'))
w.save('codes.xlsx')
# One merged cell for each of two columns, written once.
d = OpenDocumentSpreadsheet(); a = table.Table(name='Twice')
for own in ((('Quay',), ('Side',), ('Ships',)), (('North', 2, 2), (3,)), ((None, 2), (4,)), (('South',), ('West',), (5,))):
    e = table.TableRow(); a.addElement(e)
    for x, times, rows in ((*x, 1, 1)[:3] if len(x) == 1 else (*x, 1)[:3] for x in own):
        if x is None: e.addElement(table.CoveredTableCell(numbercolumnsrepeated=times)); continue
        k = dict(valuetype='float', value=x) if isinstance(x, int) else dict(valuetype='string')
        if times > 1: k |= dict(numbercolumnsrepeated=times, numberrowsspanned=rows, numbercolumnsspanned=1)
        n = table.TableCell(**k); n.addElement(P(str(x))); e.addElement(n)
d.spreadsheet.addElement(a); d.save('twice.ods')
# The hours of `hours.xlsx`, shown without their days.
d = OpenDocumentSpreadsheet(); a = table.Table(name='Hours')
for i, (x, *times) in enumerate((('Shift', 'Start', 'Worked'), *hours)):
    e = table.TableRow(); a.addElement(e)
    n = table.TableCell(valuetype='string'); n.addElement(P(x)); e.addElement(n)
    for x in times:
        n = table.TableCell(valuetype='string') if i == 0 else table.TableCell(valuetype='time', timevalue='PT%02dH%02dM00S' % (x, x * 60 % 60))
        n.addElement(P(x if i == 0 else '%02d:%02d' % (x % 24, x * 60 % 60))); e.addElement(n)
d.spreadsheet.addElement(a); d.save('hours.ods')
