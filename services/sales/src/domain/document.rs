//! Printable Sales documents (quotation, order confirmation, delivery note): an A4 business
//! letter built from a saved snapshot only, so the same revision or shipment with the same
//! letterhead revision always renders the same bytes. The layout follows DIN 5008 form B: the
//! sender line above the address window, the information block to its right, the logo top
//! right, fold marks on the left edge and the company details in a three-column footer. Text
//! uses the standard Helvetica fonts in WinAnsi encoding; characters outside it print as `?`.
use super::{Customer, DeliveryNote, Draft, Letterhead, Line, Offer, Status, letterhead::Picture};
use erp4us_values::{Decimal, Money, UnitPrice};
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref, Str, TextStr};

/// Points per millimetre.
const MM: f32 = 72.0 / 25.4;
const WIDTH: f32 = 595.0;
const HEIGHT: f32 = 842.0;
const LEFT: f32 = 70.0;
const RIGHT: f32 = 538.0;
/// Rows stop above the footer.
const BOTTOM: f32 = 122.0;
const ROW: f32 = 26.0;
const REGULAR: Name<'static> = Name(b"F1");
const BOLD: Name<'static> = Name(b"F2");
const LOGO: Name<'static> = Name(b"Logo");
const GREY: f32 = 0.45;
/// The information block (number, date, ...) right of the address window.
const FACTS: f32 = 125.0 * MM;
/// The largest logo box, top right.
const LOGO_WIDTH: f32 = 75.0 * MM;
const LOGO_HEIGHT: f32 = 22.0 * MM;

/// Column right edges (and the article column's left edge).
const POSITION: f32 = LEFT;
const ARTICLE: f32 = 96.0;
const QUANTITY: f32 = 350.0;
const UNIT_PRICE: f32 = 420.0;
const DISCOUNT: f32 = 460.0;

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
    accent: Option<(f32, f32, f32)>,
}

impl Pages {
    fn new(letterhead: Option<&Letterhead>) -> Self {
        Self {
            done: Vec::new(),
            page: Content::new(),
            y: HEIGHT - 50.0,
            accent: letterhead.and_then(Letterhead::accent),
        }
    }

    /// Fills and strokes in the accent color, or black.
    fn accent(&mut self, on: bool) {
        match self.accent.filter(|_| on) {
            Some((r, g, b)) => {
                self.page.set_fill_rgb(r, g, b).set_stroke_rgb(r, g, b);
            }
            None => {
                self.page.set_fill_gray(0.0).set_stroke_gray(0.0);
            }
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
}

/// The first page's letter head: logo, sender line, address window, information block, fold
/// marks and the document title.
fn header(
    pages: &mut Pages,
    heading: &Heading,
    customer: &Customer,
    letterhead: Option<&Letterhead>,
    logo: Option<(f32, f32)>,
) {
    if let Some((width, height)) = logo {
        let top = HEIGHT - 12.0 * MM;
        pages
            .page
            .save_state()
            .transform([width, 0.0, 0.0, height, RIGHT - width, top - height])
            .x_object(LOGO)
            .restore_state();
    } else if let Some(letterhead) = letterhead {
        pages.accent(true);
        pages.right(
            BOLD,
            14.0,
            RIGHT,
            HEIGHT - 22.0 * MM,
            &letterhead.legal_name,
        );
        pages.accent(false);
    }
    // Fold marks at 105 and 210 mm, the punch mark at 148.5 mm.
    pages.page.set_line_width(0.4).set_stroke_gray(GREY);
    for (from_top, length) in [(105.0, 4.0), (148.5, 6.0), (210.0, 4.0)] {
        let y = HEIGHT - from_top * MM;
        pages
            .page
            .move_to(4.0 * MM, y)
            .line_to((4.0 + length) * MM, y);
    }
    pages.page.stroke().set_stroke_gray(0.0);

    let window = HEIGHT - 48.5 * MM;
    if let Some(letterhead) = letterhead {
        let line = fit(&letterhead.sender_line(), REGULAR, 7.0, 85.0 * MM - 10.0);
        pages.grey(true);
        pages.text(REGULAR, 7.0, LEFT, window, &line);
        let underline = width(&line, REGULAR, 7.0);
        pages
            .page
            .set_line_width(0.3)
            .set_stroke_gray(GREY)
            .move_to(LEFT, window - 2.0)
            .line_to(LEFT + underline, window - 2.0)
            .stroke()
            .set_stroke_gray(0.0);
        pages.grey(false);
    }
    let (label, address) = if heading.ship_to {
        ("Ship to", &customer.profile.delivery_address)
    } else {
        ("Customer", &customer.profile.address)
    };
    let mut y = window - 15.0;
    pages.grey(true);
    pages.left(REGULAR, 7.0, LEFT, y, label);
    pages.grey(false);
    y -= 14.0;
    let name = fit(&customer.name, BOLD, 11.0, 85.0 * MM - 10.0);
    pages.text(BOLD, 11.0, LEFT, y, &name);
    for line in [
        format!("Attn. {}", customer.profile.contact),
        address.street.clone(),
        format!("{} {}", address.postal_code, address.city),
        address.country.clone(),
    ] {
        y -= 13.0;
        let bytes = fit(&line, REGULAR, 10.0, 85.0 * MM - 10.0);
        pages.text(REGULAR, 10.0, LEFT, y, &bytes);
    }

    let customer_number = [("Customer no.", customer.code.clone())];
    let mut y = window;
    for (label, value) in heading.facts.iter().chain(&customer_number) {
        pages.grey(true);
        pages.left(REGULAR, 9.0, FACTS, y, label);
        pages.grey(false);
        let value = fit(value, REGULAR, 9.0, RIGHT - FACTS - 70.0);
        let start = RIGHT - width(&value, REGULAR, 9.0);
        pages.text(REGULAR, 9.0, start, y, &value);
        y -= 13.0;
    }

    let title = format!("{} {}", heading.title, heading.number);
    pages.accent(true);
    pages.left(BOLD, 14.0, LEFT, HEIGHT - 103.0 * MM, &title);
    pages.accent(false);
    pages.y = HEIGHT - 103.0 * MM - 32.0;
    if let Some(notice) = &heading.notice {
        let bytes = fit(notice, BOLD, 11.0, RIGHT - LEFT);
        pages.text(BOLD, 11.0, LEFT, pages.y + 12.0, &bytes);
        pages.y -= 14.0;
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
    pages.accent(true);
    pages.rule(y - 6.0, 0.8);
    pages.accent(false);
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
        pages.left(font, 10.0, 330.0, y, label);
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

/// Renders the document as PDF bytes, with the letterhead it was issued with, if any.
pub(crate) fn render(heading: &Heading, offer: &Offer, letterhead: Option<&Letterhead>) -> Vec<u8> {
    let picture = letterhead.and_then(Letterhead::picture);
    let mut pages = Pages::new(letterhead);
    header(
        &mut pages,
        heading,
        offer.customer(),
        letterhead,
        picture.as_ref().map(logo_size),
    );
    table_head(&mut pages);
    for (index, line) in offer.lines().iter().enumerate() {
        row(&mut pages, index + 1, line);
    }
    totals(&mut pages, heading, offer);
    assemble(heading, letterhead, picture, pages)
}

/// The printed logo size: as large as fits the logo box, keeping the aspect ratio.
fn logo_size(picture: &Picture) -> (f32, f32) {
    let (width, height) = (picture.width as f32, picture.height as f32);
    let scale = (LOGO_WIDTH / width).min(LOGO_HEIGHT / height);
    (width * scale, height * scale)
}

/// Delivery note columns: right edges of the quantities.
const ORDERED: f32 = 360.0;
const DELIVERED: f32 = 420.0;
const DELIVERED_TOTAL: f32 = 480.0;

fn delivery_head(pages: &mut Pages) {
    let y = pages.y;
    pages.left(BOLD, 9.0, POSITION, y, "Pos.");
    pages.left(BOLD, 9.0, ARTICLE, y, "Article");
    pages.right(BOLD, 9.0, ORDERED, y, "Ordered");
    pages.right(BOLD, 9.0, DELIVERED, y, "Delivered");
    pages.right(BOLD, 9.0, DELIVERED_TOTAL, y, "In total");
    pages.right(BOLD, 9.0, RIGHT, y, "Open");
    pages.accent(true);
    pages.rule(y - 6.0, 0.8);
    pages.accent(false);
    pages.y = y - 20.0;
}

/// Renders the delivery note of one shipment as PDF bytes: what was delivered per line, what
/// was delivered in total and what is still open. No prices.
pub(crate) fn render_delivery_note(
    note: &DeliveryNote,
    letterhead: Option<&Letterhead>,
) -> Vec<u8> {
    let heading = Heading::delivery_note(note);
    let picture = letterhead.and_then(Letterhead::picture);
    let mut pages = Pages::new(letterhead);
    header(
        &mut pages,
        &heading,
        note.order.offer().customer(),
        letterhead,
        picture.as_ref().map(logo_size),
    );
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
    assemble(&heading, letterhead, picture, pages)
}

/// `DE22600501010001234567` → `DE22 6005 0101 0001 2345 67`.
fn iban(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    chars
        .chunks(4)
        .map(|group| group.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The three footer columns: address and contact, legal details, bank.
fn footer_columns(letterhead: &Letterhead) -> [Vec<String>; 3] {
    let address = &letterhead.address;
    let mut sender = vec![
        letterhead.legal_name.clone(),
        address.street.clone(),
        format!("{} {}", address.postal_code, address.city),
    ];
    sender.extend(letterhead.contact_lines.iter().cloned());
    let mut legal = Vec::new();
    if let Some(entry) = &letterhead.register_entry {
        legal.push(entry.clone());
    }
    if let Some(vat_id) = &letterhead.vat_id {
        legal.push(format!("VAT ID {vat_id}"));
    }
    let mut bank = Vec::new();
    if let Some(account) = &letterhead.bank {
        bank.push(account.bank_name.clone());
        bank.push(format!("IBAN {}", iban(&account.iban)));
        if let Some(bic) = &account.bic {
            bank.push(format!("BIC {bic}"));
        }
    }
    [sender, legal, bank]
}

/// Writes the footer of one page: the footer text and page number above an accent rule, and the
/// company details below it.
fn footer(
    pages: &mut Pages,
    heading: &Heading,
    letterhead: Option<&Letterhead>,
    number: usize,
    count: usize,
) {
    let numbering = format!("{}   Page {number} of {count}", heading.number);
    pages.grey(true);
    pages.right(REGULAR, 8.0, RIGHT, 104.0, &numbering);
    let Some(letterhead) = letterhead else {
        pages.grey(false);
        return;
    };
    if let Some(text) = &letterhead.footer_text {
        let bytes = fit(text, REGULAR, 7.0, RIGHT - LEFT - 140.0);
        pages.text(REGULAR, 7.0, LEFT, 104.0, &bytes);
    }
    pages.grey(false);
    pages.accent(true);
    pages.rule(97.0, 0.5);
    pages.accent(false);
    pages.grey(true);
    let column = (RIGHT - LEFT) / 3.0;
    for (index, lines) in footer_columns(letterhead).iter().enumerate() {
        let x = LEFT + column * index as f32;
        for (row, line) in lines.iter().take(7).enumerate() {
            let font = if index == 0 && row == 0 {
                BOLD
            } else {
                REGULAR
            };
            let bytes = fit(line, font, 7.0, column - 8.0);
            pages.text(font, 7.0, x, 86.0 - 8.5 * row as f32, &bytes);
        }
    }
    pages.grey(false);
}

/// The PDF file of rendered pages, with the page footers and the logo.
fn assemble(
    heading: &Heading,
    letterhead: Option<&Letterhead>,
    picture: Option<Picture>,
    mut pages: Pages,
) -> Vec<u8> {
    let last = std::mem::replace(&mut pages.page, Content::new());
    let mut written = std::mem::take(&mut pages.done);
    written.push(last);
    let count = written.len();
    let mut contents = Vec::with_capacity(count);
    for (index, page) in written.into_iter().enumerate() {
        pages.page = page;
        footer(&mut pages, heading, letterhead, index + 1, count);
        contents.push(std::mem::replace(&mut pages.page, Content::new()));
    }

    let catalog = Ref::new(1);
    let tree = Ref::new(2);
    let regular = Ref::new(3);
    let bold = Ref::new(4);
    let info = Ref::new(5);
    let logo = Ref::new(6);
    let mask = Ref::new(7);
    let first = 8;
    let count = i32::try_from(contents.len()).unwrap_or(i32::MAX);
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
    let mut document_info = pdf.document_info(info);
    document_info
        .title(TextStr(&title))
        .producer(TextStr("erp4us"));
    if let Some(letterhead) = letterhead {
        document_info.author(TextStr(&letterhead.legal_name));
    }
    document_info.finish();
    if let Some(picture) = &picture {
        let mut image = pdf.image_xobject(logo, &picture.rgb);
        image.filter(Filter::FlateDecode);
        image
            .width(i32::try_from(picture.width).unwrap_or(1))
            .height(i32::try_from(picture.height).unwrap_or(1))
            .bits_per_component(8);
        image.color_space().device_rgb();
        if picture.alpha.is_some() {
            image.s_mask(mask);
        }
        image.finish();
        if let Some(alpha) = &picture.alpha {
            let mut soft = pdf.image_xobject(mask, alpha);
            soft.filter(Filter::FlateDecode);
            soft.width(i32::try_from(picture.width).unwrap_or(1))
                .height(i32::try_from(picture.height).unwrap_or(1))
                .bits_per_component(8);
            soft.color_space().device_gray();
            soft.finish();
        }
    }
    for (content, (page_id, content_id)) in contents.into_iter().zip(&ids) {
        let mut page = pdf.page(*page_id);
        page.media_box(Rect::new(0.0, 0.0, WIDTH, HEIGHT))
            .parent(tree)
            .contents(*content_id);
        let mut resources = page.resources();
        resources.fonts().pair(REGULAR, regular).pair(BOLD, bold);
        if picture.is_some() {
            resources.x_objects().pair(LOGO, logo);
        }
        resources.finish();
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
        let bytes = render(&heading(), &offer, None);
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
        assert_eq!(render(&heading(), &offer, None), bytes);
    }

    #[test]
    fn prints_the_price_basis_of_a_price_per_several_units() {
        let one = offer(1);
        let price: UnitPrice = serde_json::from_value(
            json!({"amount": "23.78", "currency": "EUR", "per": {"value": "100", "unit": "EA"}}),
        )
        .unwrap();
        let screws =
            Product::article("PRT-3028".into(), "Synthetic screw".into(), price, false).unwrap();
        let input: OfferInput = serde_json::from_value(json!({
            "customer_id": "1a6f4c0e-2b1f-4f55-9c64-6a8f6d3c2b10",
            "lines": [{"sku": "PRT-3028", "quantity": {"value": "250", "unit": "EA"}}],
        }))
        .unwrap();
        let offer = Offer::new(&input, one.customer().clone(), &[screws]).unwrap();
        let text = String::from_utf8_lossy(&render(&heading(), &offer, None)).into_owned();
        for expected in ["(250 EA)", "(23.78)", "(per 100 EA)", "(59.45 EUR)"] {
            assert!(text.contains(expected), "{expected}");
        }
        let text = String::from_utf8_lossy(&render(&heading(), &one, None)).into_owned();
        assert!(!text.contains("(per "), "no basis for a price per one EA");
    }

    #[test]
    fn long_quotations_continue_on_further_pages() {
        let bytes = render(&heading(), &offer(50), None);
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
            None,
        );
        let text = String::from_utf8_lossy(&bytes);
        for expected in [
            "(Order confirmation SO-00000007)",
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
            None,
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
        let state = fulfillment(&order, &[], &[]).unwrap();
        assert_eq!(state.status, ShipmentStatus::NotShipped);
        assert_eq!(state.lines[0].open, each("3"));
        let shipments = [
            shipment(10, "DN-00000001", &[(first, "1", "1"), (second, "3", "3")]),
            shipment(11, "DN-00000004", &[(first, "2", "3")]),
        ];
        let partly = fulfillment(&order, &shipments[..1], &[]).unwrap();
        assert_eq!(partly.status, ShipmentStatus::PartlyShipped);
        assert_eq!(
            (&partly.lines[0].shipped, &partly.lines[0].open),
            (&each("1"), &each("2"))
        );
        assert_eq!(partly.lines[1].open.to_string(), "0 EA");
        let done = fulfillment(&order, &shipments, &[]).unwrap();
        assert_eq!(done.status, ShipmentStatus::Shipped);
        assert_eq!(done.shipments.len(), 2);

        let note = delivery_note("SO-00000007", &order, &shipments, 0).unwrap();
        assert!(!note.complete);
        let bytes = render_delivery_note(&note, None);
        let text = String::from_utf8_lossy(&bytes);
        for expected in [
            "(Delivery note DN-00000001)",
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
        assert_eq!(render_delivery_note(&note, None), bytes);
        let last = delivery_note("SO-00000007", &order, &shipments, 1).unwrap();
        assert!(last.complete);
        let text = String::from_utf8_lossy(&render_delivery_note(&last, None)).into_owned();
        assert!(text.contains("(This delivery completes your order.)"));
        assert!(delivery_note("SO-00000007", &order, &shipments, 2).is_none());
    }

    #[test]
    fn prints_the_letterhead_logo_and_footer_on_every_page() {
        use crate::domain::letterhead::tests::{letterhead, logo};
        let offer = offer(3);
        let plain = String::from_utf8_lossy(&render(&heading(), &offer, None)).into_owned();
        assert!(!plain.contains("letterhead") && !plain.contains("/Logo"));
        assert!(!plain.contains("IBAN"), "no footer without a profile");

        let mut head = letterhead();
        head.logo = Some(logo());
        let bytes = render(&heading(), &offer, Some(&head));
        assert_eq!(
            render(&heading(), &offer, Some(&head)),
            bytes,
            "deterministic"
        );
        let text = String::from_utf8_lossy(&bytes);
        for expected in [
            "/Logo Do",
            "/SMask",
            "(IBAN DE22 6005 0101 0001 2345 67)",
            "(VAT ID DE000000001)",
            "(Amtsgericht Stuttgart HRB 000001)",
            "(Managing directors: Erika Beispiel, Max Muster)",
            "(Quotation SQ-00000042)",
        ] {
            assert!(text.contains(expected), "{expected}");
        }
        let sender: String = win_ansi(&head.sender_line())
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect();
        assert!(text.contains(&format!("<{sender}>")), "sender line");

        let long = String::from_utf8_lossy(&render(&heading(), &self::offer(50), Some(&head)))
            .into_owned();
        assert_eq!(long.matches("(IBAN DE22").count(), 3, "footer on each page");
        assert_eq!(
            long.matches("/Logo Do").count(),
            1,
            "logo on the first page"
        );

        head.logo = None;
        let text = String::from_utf8_lossy(&render(&heading(), &offer, Some(&head))).into_owned();
        assert!(!text.contains("/Logo") && text.contains("(IBAN DE22"));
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
