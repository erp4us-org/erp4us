//! Printable Sales documents (quotation, order confirmation, delivery note): a plain A4 PDF built
//! from a saved snapshot only, so the same revision or shipment always renders the same bytes. Text uses the standard
//! Helvetica fonts in WinAnsi encoding; characters outside it print as `?`.
use super::{Customer, DeliveryNote, Draft, Line, Offer, Status};
use erp4us_values::{Decimal, Money, UnitPrice};
use pdf_writer::{Content, Finish, Name, Pdf, Rect, Ref, Str, TextStr};

const WIDTH: f32 = 595.0;
const HEIGHT: f32 = 842.0;
const LEFT: f32 = 50.0;
const RIGHT: f32 = WIDTH - 50.0;
const BOTTOM: f32 = 80.0;
const ROW: f32 = 26.0;
const REGULAR: Name<'static> = Name(b"F1");
const BOLD: Name<'static> = Name(b"F2");
const GREY: f32 = 0.45;

/// Column right edges (and the article column's left edge).
const POSITION: f32 = LEFT;
const ARTICLE: f32 = 80.0;
const QUANTITY: f32 = 345.0;
const UNIT_PRICE: f32 = 425.0;
const DISCOUNT: f32 = 470.0;

/// What a document prints around the offer: its title and number, the facts in the header and
/// the closing terms.
pub(crate) struct Heading {
    title: &'static str,
    number: String,
    facts: Vec<(&'static str, String)>,
    notice: Option<String>,
    terms: Vec<String>,
    /// Print the delivery address instead of the customer's address.
    ship_to: bool,
}

impl Heading {
    /// The issued quotation.
    pub(crate) fn quotation(number: &str, issued_at: &str, valid_until: &str) -> Self {
        Self {
            title: "Quotation",
            number: number.to_owned(),
            facts: vec![
                ("Number", number.to_owned()),
                ("Date", date(issued_at, false)),
                ("Valid until", date(valid_until, true)),
            ],
            notice: None,
            ship_to: false,
            terms: vec![format!(
                "This quotation is valid until {}.",
                date(valid_until, true)
            )],
        }
    }

    /// The order confirmation of a confirmed (or later cancelled) order at its current revision.
    /// `number` is the order number, or the order ID for orders confirmed before numbering.
    pub(crate) fn order_confirmation(number: &str, order: &Draft) -> Self {
        let delivery = order
            .delivery_date()
            .map_or_else(|| "to be agreed".to_owned(), str::to_owned);
        let mut facts = vec![
            ("Order", number.to_owned()),
            (
                "Date",
                date(order.confirmed_at().unwrap_or_default(), false),
            ),
            ("Revision", order.revision().to_string()),
            ("Delivery date", delivery.clone()),
        ];
        if let Some(quotation) = order.quotation_number() {
            facts.push(("Your quotation", quotation.to_owned()));
        }
        let notice = (order.status() == Status::Cancelled)
            .then(|| order.cancellation())
            .flatten()
            .map(|cancellation| {
                format!(
                    "CANCELLED on {}: {}",
                    date(&cancellation.cancelled_at, false),
                    cancellation.reason
                )
            });
        let delivery = match order.delivery_date() {
            Some(day) => format!("Requested delivery date: {day}."),
            None => "The delivery date is still to be agreed.".to_owned(),
        };
        Self {
            title: "Order confirmation",
            number: number.to_owned(),
            facts,
            notice,
            ship_to: false,
            terms: vec![
                "We confirm your order with the following lines.".to_owned(),
                delivery,
            ],
        }
    }

    /// The delivery note of one shipment of an order.
    pub(crate) fn delivery_note(note: &DeliveryNote) -> Self {
        let number = note.shipment.delivery_note_number.clone();
        let mut facts = vec![
            ("Delivery note", number.clone()),
            ("Date", date(&note.shipment.shipped_at, false)),
            ("Order", note.order_number.to_owned()),
        ];
        if let Some(day) = note.order.delivery_date() {
            facts.push(("Delivery date", day.to_owned()));
        }
        let state = if note.complete {
            "This delivery completes your order."
        } else {
            "Partial delivery: the open quantities follow in a later delivery."
        };
        Self {
            title: "Delivery note",
            number,
            facts,
            notice: None,
            ship_to: true,
            terms: vec![
                format!(
                    "We deliver the following goods for order {}.",
                    note.order_number
                ),
                state.to_owned(),
            ],
        }
    }
}

/// Helvetica and Helvetica-Bold advance widths (per 1000 em) for ASCII 32..=126.
const HELVETICA: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
    611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
    222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];
const HELVETICA_BOLD: [u16; 95] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611, 975, 722, 722, 722, 722, 667,
    611, 778, 722, 278, 556, 722, 611, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 333, 278, 333, 584, 556, 333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556,
    278, 889, 611, 611, 611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584,
];

/// Maps text to WinAnsi bytes.
fn win_ansi(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| match c {
            ' '..='~' => c as u8,
            '\u{A0}'..='\u{FF}' => c as u8,
            '€' => 0x80,
            '…' => 0x85,
            '‘' => 0x91,
            '’' => 0x92,
            '“' => 0x93,
            '”' => 0x94,
            '•' => 0x95,
            '–' => 0x96,
            '—' => 0x97,
            c if c.is_control() => b' ',
            _ => b'?',
        })
        .collect()
}

fn width(bytes: &[u8], font: Name, size: f32) -> f32 {
    let table = if font == BOLD {
        &HELVETICA_BOLD
    } else {
        &HELVETICA
    };
    let units: u32 = bytes
        .iter()
        .map(|&b| {
            b.checked_sub(32)
                .and_then(|index| table.get(usize::from(index)))
                .map_or(556, |&w| u32::from(w))
        })
        .sum();
    units as f32 * size / 1000.0
}

/// Cuts text to fit `max` points, ending with `...` when shortened.
fn fit(text: &str, font: Name, size: f32, max: f32) -> Vec<u8> {
    let mut bytes = win_ansi(text);
    if width(&bytes, font, size) <= max {
        return bytes;
    }
    while !bytes.is_empty() && width(&bytes, font, size) + width(b"...", font, size) > max {
        bytes.pop();
    }
    bytes.extend_from_slice(b"...");
    bytes
}

/// `1234567.5` → `1,234,567.50`: thousands separators and at least two fractional digits.
fn amount(text: &str) -> String {
    let (sign, digits) = text
        .strip_prefix('-')
        .map_or(("", text), |rest| ("-", rest));
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let mut grouped = String::new();
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    format!("{sign}{grouped}.{fraction:0<2}")
}

fn money(value: &Money) -> String {
    format!("{} {}", amount(&value.amount()), value.currency())
}

fn price(value: &UnitPrice) -> String {
    amount(&value.amount.to_string())
}

/// `per 100 EA` for a price per more than one unit; nothing for a price per one.
fn basis(value: &UnitPrice) -> Option<String> {
    let one = value.per.value.units() == 10i128.pow(u32::from(value.per.value.scale()));
    (!one).then(|| format!("per {}", value.per))
}

fn percent(value: &Decimal) -> String {
    format!("{value} %")
}

/// `2026-12-31T10:00:00Z` → `2026-12-31`, and with `time` → `2026-12-31 10:00 UTC`.
fn date(timestamp: &str, time: bool) -> String {
    match (timestamp.get(..10), timestamp.get(11..16)) {
        (Some(day), Some(clock)) if time => format!("{day} {clock} UTC"),
        (Some(day), _) => day.to_owned(),
        _ => timestamp.to_owned(),
    }
}

struct Pages {
    done: Vec<Content>,
    page: Content,
    y: f32,
}

impl Pages {
    fn new() -> Self {
        Self {
            done: Vec::new(),
            page: Content::new(),
            y: HEIGHT - 50.0,
        }
    }

    fn text(&mut self, font: Name, size: f32, x: f32, y: f32, bytes: &[u8]) {
        self.page
            .begin_text()
            .set_font(font, size)
            .next_line(x, y)
            .show(Str(bytes))
            .end_text();
    }

    fn left(&mut self, font: Name, size: f32, x: f32, y: f32, text: &str) {
        self.text(font, size, x, y, &win_ansi(text));
    }

    fn right(&mut self, font: Name, size: f32, x: f32, y: f32, text: &str) {
        let bytes = win_ansi(text);
        let start = x - width(&bytes, font, size);
        self.text(font, size, start, y, &bytes);
    }

    fn grey(&mut self, on: bool) {
        let gray = if on { GREY } else { 0.0 };
        self.page.set_fill_gray(gray);
    }

    fn rule(&mut self, y: f32, line_width: f32) {
        self.page
            .set_line_width(line_width)
            .move_to(LEFT, y)
            .line_to(RIGHT, y)
            .stroke();
    }

    /// Starts a new page unless `needed` points still fit above the footer.
    fn reserve(&mut self, needed: f32) -> bool {
        if self.y - needed >= BOTTOM {
            return false;
        }
        let page = std::mem::replace(&mut self.page, Content::new());
        self.done.push(page);
        self.y = HEIGHT - 50.0;
        true
    }

    fn finish(mut self) -> Vec<Content> {
        self.done.push(self.page);
        self.done
    }
}

fn header(pages: &mut Pages, heading: &Heading, customer: &Customer) {
    let top = pages.y;
    pages.grey(true);
    pages.left(REGULAR, 9.0, LEFT, top, "[Company letterhead]");
    pages.grey(false);
    pages.right(BOLD, 20.0, RIGHT, top - 6.0, heading.title);
    let customer_number = [("Customer no.", customer.code.clone())];
    let mut y = top - 34.0;
    for (label, value) in heading.facts.iter().chain(&customer_number) {
        pages.grey(true);
        pages.left(REGULAR, 9.0, 360.0, y, label);
        pages.grey(false);
        pages.right(REGULAR, 9.0, RIGHT, y, value);
        y -= 13.0;
    }

    let (label, address) = if heading.ship_to {
        ("Ship to", &customer.profile.delivery_address)
    } else {
        ("Customer", &customer.profile.address)
    };
    let mut y = top - 60.0;
    pages.grey(true);
    pages.left(REGULAR, 7.0, LEFT, y + 14.0, label);
    pages.grey(false);
    let name = fit(&customer.name, BOLD, 11.0, 280.0);
    pages.text(BOLD, 11.0, LEFT, y, &name);
    for line in [
        format!("Attn. {}", customer.profile.contact),
        address.street.clone(),
        format!("{} {}", address.postal_code, address.city),
        address.country.clone(),
    ] {
        y -= 13.0;
        let bytes = fit(&line, REGULAR, 10.0, 280.0);
        pages.text(REGULAR, 10.0, LEFT, y, &bytes);
    }
    pages.y = top - 165.0;
    if let Some(notice) = &heading.notice {
        let bytes = fit(notice, BOLD, 11.0, RIGHT - LEFT);
        pages.text(BOLD, 11.0, LEFT, pages.y + 20.0, &bytes);
        pages.y -= 10.0;
    }
}

fn table_head(pages: &mut Pages) {
    let y = pages.y;
    pages.left(BOLD, 9.0, POSITION, y, "Pos.");
    pages.left(BOLD, 9.0, ARTICLE, y, "Article");
    pages.right(BOLD, 9.0, QUANTITY, y, "Quantity");
    pages.right(BOLD, 9.0, UNIT_PRICE, y, "Unit price");
    pages.right(BOLD, 9.0, DISCOUNT, y, "Disc.");
    pages.right(BOLD, 9.0, RIGHT, y, "Net");
    pages.rule(y - 6.0, 0.8);
    pages.y = y - 20.0;
}

fn row(pages: &mut Pages, position: usize, line: &Line) {
    if pages.reserve(ROW) {
        table_head(pages);
    }
    let y = pages.y;
    pages.left(REGULAR, 9.0, POSITION, y, &position.to_string());
    let name = fit(line.name(), REGULAR, 9.0, QUANTITY - ARTICLE - 60.0);
    pages.text(REGULAR, 9.0, ARTICLE, y, &name);
    pages.grey(true);
    let reference = match line.product_revision() {
        Some(revision) => format!("{} rev. {revision}", line.sku()),
        None => line.sku().to_owned(),
    };
    pages.left(REGULAR, 7.5, ARTICLE, y - 10.0, &reference);
    if let Some(basis) = basis(line.unit_price()) {
        pages.right(REGULAR, 7.5, UNIT_PRICE, y - 10.0, &basis);
    }
    pages.grey(false);
    pages.right(REGULAR, 9.0, QUANTITY, y, &line.quantity().to_string());
    pages.right(REGULAR, 9.0, UNIT_PRICE, y, &price(line.unit_price()));
    if let Some(discount) = line.discount_percent() {
        pages.right(REGULAR, 9.0, DISCOUNT, y, &percent(discount));
    }
    pages.right(REGULAR, 9.0, RIGHT, y, &money(line.net()));
    pages.y = y - ROW;
}

fn totals(pages: &mut Pages, heading: &Heading, offer: &Offer) {
    pages.reserve(120.0);
    pages.rule(pages.y + ROW - 14.0, 0.5);
    let mut y = pages.y - 4.0;
    let mut sum = |pages: &mut Pages, font: Name, label: &str, value: String| {
        pages.left(font, 10.0, 340.0, y, label);
        pages.right(font, 10.0, RIGHT, y, &value);
        y -= 15.0;
    };
    if let Some((rate, discount)) = offer.discount() {
        sum(pages, REGULAR, "Subtotal", money(offer.subtotal()));
        let label = format!("Discount {}", percent(rate));
        sum(pages, REGULAR, &label, format!("-{}", money(discount)));
    }
    sum(pages, BOLD, "Total (net)", money(offer.total_amount()));
    y -= 20.0;
    let payment = format!(
        "Payment within {} days net. All amounts in {}, excluding taxes.",
        offer.customer().profile.payment_days,
        offer.total_amount().currency()
    );
    for text in heading.terms.iter().chain([&payment]) {
        let bytes = fit(text, REGULAR, 9.0, RIGHT - LEFT);
        pages.text(REGULAR, 9.0, LEFT, y, &bytes);
        y -= 13.0;
    }
}

/// Renders the document as PDF bytes.
pub(crate) fn render(heading: &Heading, offer: &Offer) -> Vec<u8> {
    let mut pages = Pages::new();
    header(&mut pages, heading, offer.customer());
    table_head(&mut pages);
    for (index, line) in offer.lines().iter().enumerate() {
        row(&mut pages, index + 1, line);
    }
    totals(&mut pages, heading, offer);
    assemble(heading, pages.finish())
}

/// Delivery note columns: right edges of the quantities.
const ORDERED: f32 = 360.0;
const DELIVERED: f32 = 425.0;
const DELIVERED_TOTAL: f32 = 485.0;

fn delivery_head(pages: &mut Pages) {
    let y = pages.y;
    pages.left(BOLD, 9.0, POSITION, y, "Pos.");
    pages.left(BOLD, 9.0, ARTICLE, y, "Article");
    pages.right(BOLD, 9.0, ORDERED, y, "Ordered");
    pages.right(BOLD, 9.0, DELIVERED, y, "Delivered");
    pages.right(BOLD, 9.0, DELIVERED_TOTAL, y, "In total");
    pages.right(BOLD, 9.0, RIGHT, y, "Open");
    pages.rule(y - 6.0, 0.8);
    pages.y = y - 20.0;
}

/// Renders the delivery note of one shipment as PDF bytes: what was delivered per line, what
/// was delivered in total and what is still open. No prices.
pub(crate) fn render_delivery_note(note: &DeliveryNote) -> Vec<u8> {
    let heading = Heading::delivery_note(note);
    let mut pages = Pages::new();
    header(&mut pages, &heading, note.order.offer().customer());
    delivery_head(&mut pages);
    for (index, line) in note.lines.iter().enumerate() {
        if pages.reserve(ROW) {
            delivery_head(&mut pages);
        }
        let y = pages.y;
        pages.left(REGULAR, 9.0, POSITION, y, &(index + 1).to_string());
        let name = fit(&line.name, REGULAR, 9.0, ORDERED - ARTICLE - 60.0);
        pages.text(REGULAR, 9.0, ARTICLE, y, &name);
        pages.grey(true);
        let reference = match &line.product_revision {
            Some(revision) => format!("{} rev. {revision}", line.sku),
            None => line.sku.clone(),
        };
        pages.left(REGULAR, 7.5, ARTICLE, y - 10.0, &reference);
        pages.grey(false);
        let or_dash = |quantity: &Option<erp4us_values::Quantity>| {
            quantity
                .as_ref()
                .map_or_else(|| "-".to_owned(), ToString::to_string)
        };
        pages.right(REGULAR, 9.0, ORDERED, y, &or_dash(&line.ordered));
        pages.right(BOLD, 9.0, DELIVERED, y, &line.delivered.to_string());
        pages.right(
            REGULAR,
            9.0,
            DELIVERED_TOTAL,
            y,
            &line.delivered_total.to_string(),
        );
        pages.right(REGULAR, 9.0, RIGHT, y, &or_dash(&line.open));
        pages.y = y - ROW;
    }
    pages.reserve(80.0);
    pages.rule(pages.y + ROW - 14.0, 0.5);
    let mut y = pages.y - 10.0;
    for text in &heading.terms {
        let bytes = fit(text, REGULAR, 9.0, RIGHT - LEFT);
        pages.text(REGULAR, 9.0, LEFT, y, &bytes);
        y -= 13.0;
    }
    y -= 30.0;
    pages.left(REGULAR, 9.0, LEFT, y, "Goods received in good order:");
    pages
        .page
        .set_line_width(0.5)
        .move_to(LEFT, y - 30.0)
        .line_to(LEFT + 200.0, y - 30.0)
        .stroke();
    pages.grey(true);
    pages.left(REGULAR, 7.0, LEFT, y - 40.0, "Date, signature");
    pages.grey(false);
    assemble(&heading, pages.finish())
}

/// The PDF file of rendered pages, with the page footer.
fn assemble(heading: &Heading, pages: Vec<Content>) -> Vec<u8> {
    let catalog = Ref::new(1);
    let tree = Ref::new(2);
    let regular = Ref::new(3);
    let bold = Ref::new(4);
    let info = Ref::new(5);
    let first = 6;
    let count = i32::try_from(pages.len()).unwrap_or(i32::MAX);
    let ids: Vec<(Ref, Ref)> = (0..count)
        .map(|index| {
            let page = first + 2 * index;
            (Ref::new(page), Ref::new(page + 1))
        })
        .collect();

    let mut pdf = Pdf::new();
    pdf.set_version(1, 4);
    pdf.catalog(catalog).pages(tree);
    pdf.pages(tree)
        .kids(ids.iter().map(|(page, _)| *page))
        .count(count);
    for (id, font) in [(regular, "Helvetica"), (bold, "Helvetica-Bold")] {
        pdf.type1_font(id)
            .base_font(Name(font.as_bytes()))
            .encoding_predefined(Name(b"WinAnsiEncoding"));
    }
    let title = format!("{} {}", heading.title, heading.number);
    pdf.document_info(info)
        .title(TextStr(&title))
        .producer(TextStr("erp4us"));
    for (number, (mut content, (page_id, content_id))) in pages.into_iter().zip(&ids).enumerate() {
        let footer = win_ansi(&format!(
            "{}   Page {} of {}",
            heading.number,
            number + 1,
            count
        ));
        let x = RIGHT - width(&footer, REGULAR, 8.0);
        content
            .set_fill_gray(GREY)
            .begin_text()
            .set_font(REGULAR, 8.0)
            .next_line(x, 40.0)
            .show(Str(&footer))
            .end_text();
        let mut page = pdf.page(*page_id);
        page.media_box(Rect::new(0.0, 0.0, WIDTH, HEIGHT))
            .parent(tree)
            .contents(*content_id);
        page.resources()
            .fonts()
            .pair(REGULAR, regular)
            .pair(BOLD, bold);
        page.finish();
        pdf.stream(*content_id, &content.finish());
    }
    pdf.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::offer::OfferInput;
    use crate::domain::{Customer, Product};
    use serde_json::json;

    fn offer(lines: usize) -> Offer {
        let customer: Customer = serde_json::from_value(json!({
            "id": "1a6f4c0e-2b1f-4f55-9c64-6a8f6d3c2b10",
            "revision": 1,
            "code": "CUS-SYNTH",
            "name": "Synthetische Kundin GmbH – Müller",
            "profile": {
                "contact": "Synthetic Buyer",
                "address": {"street": "Example 1", "postal_code": "10115", "city": "Berlin", "country": "DE"},
                "delivery_address": {"street": "Example 1", "postal_code": "10115", "city": "Berlin", "country": "DE"},
                "payment_days": 30,
                "currency": "EUR",
                "language": "de",
            },
        }))
        .unwrap();
        let input: OfferInput = serde_json::from_value(json!({
            "customer_id": "1a6f4c0e-2b1f-4f55-9c64-6a8f6d3c2b10",
            "lines": vec![json!({"sku": "NM-1000", "product_revision": "A",
                                 "quantity": {"value": "3", "unit": "EA"},
                                 "discount_percent": "5"}); lines],
            "discount_percent": "2",
        }))
        .unwrap();
        let product = Product::revision_of(
            "NM-1000".into(),
            "A".into(),
            "Synthetic linear module with a rather long name (Ø 40 mm)".into(),
            "2490.00",
        )
        .unwrap();
        Offer::new(&input, customer, &[product]).unwrap()
    }

    fn heading() -> Heading {
        Heading::quotation(
            "SQ-00000042",
            "2026-12-14T09:30:00Z",
            "2027-01-13T23:00:00Z",
        )
    }

    #[test]
    fn renders_a_deterministic_pdf_with_every_line_and_the_totals() {
        let offer = offer(3);
        let bytes = render(&heading(), &offer);
        assert!(bytes.starts_with(b"%PDF-1.4"));
        assert!(bytes.ends_with(b"%%EOF") || bytes.ends_with(b"%%EOF\n"));
        // Content streams are uncompressed, so the printed text is searchable.
        let text = String::from_utf8_lossy(&bytes);
        for expected in [
            "(SQ-00000042)",
            "(2027-01-13 23:00 UTC)",
            "(CUS-SYNTH)",
            "(7,096.50 EUR)",
            "(5 %)",
            "(21,289.50 EUR)",
            "(-425.79 EUR)",
            "(20,863.71 EUR)",
            "(Payment within 30 days net. All amounts in EUR, excluding taxes.)",
            "/Count 1",
        ] {
            assert!(text.contains(expected), "{expected}");
        }
        // Non-ASCII WinAnsi text is written as a hex string.
        let name: String = win_ansi("Synthetische Kundin GmbH – Müller")
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect();
        assert!(text.contains(&format!("<{name}>")), "customer name");
        assert_eq!(render(&heading(), &offer), bytes);
    }

    #[test]
    fn prints_the_price_basis_of_a_price_per_several_units() {
        let one = offer(1);
        let price: UnitPrice = serde_json::from_value(
            json!({"amount": "23.78", "currency": "EUR", "per": {"value": "100", "unit": "EA"}}),
        )
        .unwrap();
        let screws = Product::article("PRT-3028".into(), "Synthetic screw".into(), price).unwrap();
        let input: OfferInput = serde_json::from_value(json!({
            "customer_id": "1a6f4c0e-2b1f-4f55-9c64-6a8f6d3c2b10",
            "lines": [{"sku": "PRT-3028", "quantity": {"value": "250", "unit": "EA"}}],
        }))
        .unwrap();
        let offer = Offer::new(&input, one.customer().clone(), &[screws]).unwrap();
        let text = String::from_utf8_lossy(&render(&heading(), &offer)).into_owned();
        for expected in ["(250 EA)", "(23.78)", "(per 100 EA)", "(59.45 EUR)"] {
            assert!(text.contains(expected), "{expected}");
        }
        let text = String::from_utf8_lossy(&render(&heading(), &one)).into_owned();
        assert!(!text.contains("(per "), "no basis for a price per one EA");
    }

    #[test]
    fn long_quotations_continue_on_further_pages() {
        let bytes = render(&heading(), &offer(50));
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/Count 3"), "page count");
        assert!(text.contains("Page 3 of 3"));
        assert_eq!(text.matches("(Article)").count(), 3);
    }

    #[test]
    fn an_order_confirmation_names_the_delivery_date_and_a_cancellation() {
        use crate::domain::{Cancellation, QuotationSource};
        use uuid::Uuid;
        let source = QuotationSource {
            id: Uuid::from_u128(1),
            quotation_number: "SQ-00000042".into(),
            accepted_revision: 2,
        };
        let order = Draft::from_quotation(
            Uuid::from_u128(2),
            &offer(2),
            "2026-12-14T09:30:00Z".into(),
            source,
            Some("2027-01-20".into()),
        )
        .confirmed("2026-12-14T10:00:00Z".into(), Uuid::from_u128(3));
        let bytes = render(
            &Heading::order_confirmation("SO-00000007", &order),
            order.offer(),
        );
        let text = String::from_utf8_lossy(&bytes);
        for expected in [
            "(Order confirmation)",
            "(SO-00000007)",
            "(2027-01-20)",
            "(SQ-00000042)",
            "(Requested delivery date: 2027-01-20.)",
            "(We confirm your order with the following lines.)",
            "(14,193.00 EUR)",
        ] {
            assert!(text.contains(expected), "{expected}");
        }
        assert!(!text.contains("CANCELLED"));
        let cancelled = order
            .cancelled(Cancellation {
                reason: "Customer withdrew".into(),
                cancelled_at: "2026-12-15T08:00:00Z".into(),
                cancelled_by: "actor".into(),
            })
            .unwrap();
        let bytes = render(
            &Heading::order_confirmation("SO-00000007", &cancelled),
            cancelled.offer(),
        );
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("(CANCELLED on 2026-12-15: Customer withdrew)"));
    }

    #[test]
    fn a_delivery_note_shows_delivered_total_and_open_quantities_without_prices() {
        use crate::domain::shipment::{
            ShipmentStatus,
            tests::{each, shipment},
        };
        use crate::domain::{QuotationSource, delivery_note, fulfillment};
        use uuid::Uuid;
        let source = QuotationSource {
            id: Uuid::from_u128(1),
            quotation_number: "SQ-00000042".into(),
            accepted_revision: 2,
        };
        let order = Draft::from_quotation(
            Uuid::from_u128(2),
            &offer(2),
            "2026-12-14T09:30:00Z".into(),
            source,
            Some("2027-01-20".into()),
        )
        .confirmed("2026-12-14T10:00:00Z".into(), Uuid::from_u128(3));
        let [first, second] = [0, 1].map(|index| order.offer().lines()[index].id);
        let state = fulfillment(&order, &[]).unwrap();
        assert_eq!(state.status, ShipmentStatus::NotShipped);
        assert_eq!(state.lines[0].open, each("3"));
        let shipments = [
            shipment(10, "DN-00000001", &[(first, "1", "1"), (second, "3", "3")]),
            shipment(11, "DN-00000004", &[(first, "2", "3")]),
        ];
        let partly = fulfillment(&order, &shipments[..1]).unwrap();
        assert_eq!(partly.status, ShipmentStatus::PartlyShipped);
        assert_eq!(
            (&partly.lines[0].shipped, &partly.lines[0].open),
            (&each("1"), &each("2"))
        );
        assert_eq!(partly.lines[1].open.to_string(), "0 EA");
        let done = fulfillment(&order, &shipments).unwrap();
        assert_eq!(done.status, ShipmentStatus::Shipped);
        assert_eq!(done.shipments.len(), 2);

        let note = delivery_note("SO-00000007", &order, &shipments, 0).unwrap();
        assert!(!note.complete);
        let bytes = render_delivery_note(&note);
        let text = String::from_utf8_lossy(&bytes);
        for expected in [
            "(Delivery note)",
            "(DN-00000001)",
            "(SO-00000007)",
            "(2026-12-16)",
            "(Ship to)",
            "(In total)",
            "(Partial delivery: the open quantities follow in a later delivery.)",
            "(2 EA)",
        ] {
            assert!(text.contains(expected), "{expected}");
        }
        assert!(!text.contains("EUR"), "no prices on a delivery note");
        assert_eq!(render_delivery_note(&note), bytes);
        let last = delivery_note("SO-00000007", &order, &shipments, 1).unwrap();
        assert!(last.complete);
        let text = String::from_utf8_lossy(&render_delivery_note(&last)).into_owned();
        assert!(text.contains("(This delivery completes your order.)"));
        assert!(delivery_note("SO-00000007", &order, &shipments, 2).is_none());
    }

    #[test]
    fn formats_amounts_for_print() {
        assert_eq!(amount("0.5"), "0.50");
        assert_eq!(amount("1234567.125"), "1,234,567.125");
        assert_eq!(amount("100"), "100.00");
        assert_eq!(amount("-1000.00"), "-1,000.00");
        assert_eq!(date("2027-01-13T23:00:00.5Z", true), "2027-01-13 23:00 UTC");
        assert_eq!(win_ansi("€ä\u{1F600}\n"), b"\x80\xe4? ");
        let cut = fit(&"W".repeat(200), REGULAR, 9.0, 100.0);
        assert!(cut.ends_with(b"...") && width(&cut, REGULAR, 9.0) <= 100.0);
    }
}
