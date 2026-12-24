//! Pure interactive-PDF-form model (#446): the widget description the
//! pdfium worker extracts, tab order and focus traversal, value
//! validation, flat-form overlay fields, and the local Contacts AutoFill
//! classifier. GPUI-free and pdfium-free, exactly like [`crate::pdf_edit`]
//! and [`crate::pdf_markup`]; the worker (omni-pane `pdf/forms.rs`) owns
//! the pdfium reads and writes and the viewer owns the input overlays.

/// The most flat-form overlay fields one page may carry (#446), mirroring
/// the shape and redaction caps' honesty about session and saved-PDF bloat.
pub const MAX_FORM_OVERLAYS_PER_PAGE: usize = 256;

/// The shortest rule a flat-form detection accepts as a blank underline
/// (in normalized page width), so hairline strokes and table rules do not
/// become fields.
pub const MIN_FORM_OVERLAY_EXTENT: f64 = 0.005;

/// The kind of one AcroForm widget. Push buttons carry no value and are
/// not extracted; signature fields are excluded the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormFieldKind {
    Text,
    CheckBox,
    RadioButton,
    ComboBox,
    ListBox,
}

impl FormFieldKind {
    /// The noun the UI, tooltips and refusal messages use.
    pub fn label(self) -> &'static str {
        match self {
            FormFieldKind::Text => "text field",
            FormFieldKind::CheckBox => "checkbox",
            FormFieldKind::RadioButton => "radio button",
            FormFieldKind::ComboBox => "dropdown",
            FormFieldKind::ListBox => "list box",
        }
    }
}

/// One editable AcroForm widget, as extracted by the worker. `key` is the
/// stable identity across page moves (`field full name` plus the kid's
/// index inside a radio/checkbox group); `page` is the widget's current
/// page index and `rect` the widget box normalized against the rendered
/// page, `y` from the top — the same space every other overlay uses.
#[derive(Clone, Debug, PartialEq)]
pub struct FormField {
    pub key: String,
    pub name: String,
    pub kind: FormFieldKind,
    pub page: u32,
    /// Normalized `(x, y, w, h)` against the rendered page, top-left
    /// origin. Widgets off-page or degenerate keep their clamped box.
    pub rect: (f32, f32, f32, f32),
    /// The current text value (text fields and editable combos).
    pub value: Option<String>,
    /// Checkbox and radio state. For a radio group every kid reports its
    /// own checked state; the group's value is the checked kid's export
    /// value, which the worker resolves.
    pub is_checked: bool,
    /// Option labels for choice fields, in document order.
    pub options: Vec<String>,
    /// The AcroForm ReadOnly flag: the widget is extracted (so tabbing
    /// sees it) but every write refuses.
    pub read_only: bool,
}

impl FormField {
    /// Whether a click or keystroke may change this field's value.
    pub fn editable(&self) -> bool {
        !self.read_only
    }
}

/// One form field value change the session records (#446). Field values
/// live in the worker document like markup annotations; the session keeps
/// this map as its honest memory that they changed, so form edits share
/// the one dirty flag, the one undo history, and ride page undo/redo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormFieldValue {
    /// Replace a text field's (or editable combo's) value. Empty clears.
    Text(String),
    /// Set a checkbox's or radio kid's checked state.
    Checked(bool),
    /// Select an option of a choice field by label; `None` clears.
    Selection(Option<String>),
}

impl FormFieldValue {
    /// Whether `value` is a legal new value for `field`: choice fields
    /// accept only their own option labels (or a clear), checked writes
    /// only target button fields, text writes only value fields.
    pub fn is_valid_for(&self, field: &FormField) -> bool {
        if field.read_only {
            return false;
        }
        match self {
            FormFieldValue::Checked(_) => matches!(
                field.kind,
                FormFieldKind::CheckBox | FormFieldKind::RadioButton
            ),
            FormFieldValue::Selection(selection) => {
                matches!(field.kind, FormFieldKind::ComboBox | FormFieldKind::ListBox)
                    && selection
                        .as_ref()
                        .is_none_or(|label| field.options.iter().any(|o| o == label))
            }
            FormFieldValue::Text(_) => matches!(
                field.kind,
                FormFieldKind::Text | FormFieldKind::ComboBox | FormFieldKind::ListBox
            ),
        }
    }
}

/// Sort field indices into document tab order (#446): page order first,
/// then top-to-bottom rows (fields whose vertical centers sit within a
/// band of half the taller field's height share a row), left-to-right
/// inside a row. The PDF's explicit `/Tabs` metadata is not exposed by
/// pdfium-render, so reading order is the honest, documented fallback.
pub fn tab_order(fields: &[FormField]) -> Vec<usize> {
    let mut indexed: Vec<(usize, &FormField)> = fields.iter().enumerate().collect();
    indexed.sort_by(|a, b| {
        let (ai, a) = a;
        let (bi, b) = b;
        if a.page != b.page {
            return a.page.cmp(&b.page);
        }
        let (ax, ay, _, ah) = a.rect;
        let (bx, by, _, bh) = b.rect;
        let a_center = f64::from(ay) + f64::from(ah) / 2.0;
        let b_center = f64::from(by) + f64::from(bh) / 2.0;
        let band = f64::from(ah.max(bh)) / 2.0;
        let same_row = (a_center - b_center).abs() <= band;
        if same_row {
            // Same visual row: left-to-right, ties keep document order.
            ax.total_cmp(&bx).then(ai.cmp(bi))
        } else {
            a_center.total_cmp(&b_center)
        }
    });
    indexed.into_iter().map(|(i, _)| i).collect()
}

/// One step of Tab/Shift-Tab focus traversal over the tab order (#446).
/// Wraps at both ends, mirroring Preview's form tabbing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FormFieldFocus {
    /// Indices into the viewer's field list, in tab order.
    pub order: Vec<usize>,
    /// The focused list index, if any.
    pub cursor: Option<usize>,
}

impl FormFieldFocus {
    /// A focus state over `fields` starting at the first tab-order entry
    /// (or none for an empty list).
    pub fn beginning(fields: &[FormField]) -> Self {
        let mut order = tab_order(fields);
        order.retain(|&i| fields[i].editable());
        Self {
            order,
            cursor: None,
        }
    }

    /// Move `step` entries forward (or backward for negative steps),
    /// wrapping. Returns the newly focused field's list index.
    pub fn step(&mut self, step: isize) -> Option<usize> {
        if self.order.is_empty() {
            return None;
        }
        let len = self.order.len() as isize;
        let at = match self.cursor {
            Some(current) => {
                let at = self.order.iter().position(|&i| i == current)?;
                (at as isize + step).rem_euclid(len)
            }
            None if step >= 0 => 0,
            None => len - 1,
        };
        self.cursor = self.order.get(at as usize).copied();
        self.cursor
    }

    /// Focus the field at list `index` when it is tabbable.
    pub fn focus(&mut self, index: usize) {
        if self.order.contains(&index) {
            self.cursor = Some(index);
        }
    }

    pub fn clear(&mut self) {
        self.cursor = None;
    }

    /// The focused field, when any.
    pub fn current<'a>(&self, fields: &'a [FormField]) -> Option<&'a FormField> {
        self.cursor.and_then(|i| fields.get(i))
    }
}

/// One editable text overlay placed over a detected blank of a flat PDF
/// (#446): a rectangle in normalized rendered-page space plus the text
/// the user typed. Session-owned exactly like redaction marks — the
/// worker bakes the text into page content, the session rides it through
/// undo and page moves.
#[derive(Clone, Debug, PartialEq)]
pub struct FormFieldOverlay {
    pub rect: (f64, f64, f64, f64),
    pub text: String,
}

// Construction validates the rect as finite and on-page (see
// `FormFieldOverlay::new`); hand-built values keep PartialEq semantics
// like `RedactionMark` does.
impl Eq for FormFieldOverlay {}

impl FormFieldOverlay {
    /// Round-trip validation, mirroring [`crate::pdf_redact::RedactionMark`]:
    /// non-finite, off-page, or sub-minimum boxes refuse.
    pub fn new(rect: (f64, f64, f64, f64)) -> Option<Self> {
        let (x, y, w, h) = rect;
        let finite = [x, y, w, h].into_iter().all(f64::is_finite);
        let inside = finite && x >= 0.0 && y >= 0.0 && x + w <= 1.0 && y + h <= 1.0;
        let real = w >= MIN_FORM_OVERLAY_EXTENT && h >= MIN_FORM_OVERLAY_EXTENT;
        (inside && real).then_some(Self {
            rect,
            text: String::new(),
        })
    }

    pub fn with_text(mut self, text: String) -> Self {
        self.text = text;
        self
    }

    /// Turn with the page, so the box keeps covering the same blank.
    pub fn turn(&mut self, quarter_turns: i32) {
        for _ in 0..quarter_turns.rem_euclid(4) {
            let (x, y, w, h) = self.rect;
            self.rect = ((1.0 - y - h).max(0.0), x, h, w);
        }
    }

    /// Move the overlay by a normalized delta, clamped onto the page.
    pub fn moved(self, dx: f64, dy: f64) -> Self {
        let (x, y, w, h) = self.rect;
        let x = (x + dx).clamp(0.0, 1.0 - w);
        let y = (y + dy).clamp(0.0, 1.0 - h);
        Self {
            rect: (x, y, w, h),
            ..self
        }
    }
}

/// Why Contacts AutoFill (#446) would suggest a value for one field: a
/// pure classifier over the field's full name (and the document's field
/// vocabulary stays local — no network, ever).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutofillKind {
    FullName,
    Email,
    Phone,
    StreetAddress,
    City,
    State,
    Zip,
    Organization,
}

/// Classify one AcroForm field name for AutoFill suggestions. Common
/// contract-form vocabulary matches loosely: "Full Name", "E-mail
/// Address", "Phone (Mobile)", "Street Address", "City", "State", "ZIP /
/// Postal Code", "Company / Organization". `None` for anything else.
pub fn classify_field_name(name: &str) -> Option<AutofillKind> {
    let words = name_words(name);
    let has = |word: &str| words.iter().any(|w| w == word);
    let joined = words.concat();
    let holds = |needle: &str| joined.contains(needle);
    if holds("email") {
        Some(AutofillKind::Email)
    } else if holds("phone") || has("mobile") || has("tel") {
        Some(AutofillKind::Phone)
    } else if holds("street") || holds("addressline") || has("address1") || has("addr") {
        Some(AutofillKind::StreetAddress)
    } else if has("zip") || holds("zipcode") || holds("postal") {
        Some(AutofillKind::Zip)
    } else if has("city") || has("town") {
        Some(AutofillKind::City)
    } else if has("state") || has("province") || has("region") {
        Some(AutofillKind::State)
    } else if holds("company") || holds("organization") || holds("organisation") || has("employer")
    {
        Some(AutofillKind::Organization)
    } else if has("address") {
        Some(AutofillKind::StreetAddress)
    } else if has("name") || holds("fullname") || holds("yourname") {
        Some(AutofillKind::FullName)
    } else {
        None
    }
}

/// The lowercase words of a field name, split on punctuation and on
/// `camelCase` boundaries.
fn name_words(name: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut lower_before = false;
    for c in name
        .replace("E-mail", "Email")
        .replace("e-mail", "email")
        .chars()
    {
        if !c.is_alphanumeric() || (c.is_uppercase() && lower_before) {
            words.push(String::new());
        }
        lower_before = c.is_lowercase();
        if c.is_alphanumeric()
            && let Some(word) = words.last_mut()
        {
            word.extend(c.to_lowercase());
        }
    }
    words.retain(|word| !word.is_empty());
    words
}

/// One local Contacts AutoFill suggestion (#446): the classified kind and
/// the value Contacts reported. Suggestions live in memory only; nothing
/// writes back to the PDF until the user accepts one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutofillSuggestion {
    pub kind: AutofillKind,
    pub value: String,
}

/// The suggestions that apply to `field`: matching kind first, full name
/// as a graceful fallback for unrecognized personal-name fields.
pub fn suggestions_for_field<'a>(
    field: &FormField,
    suggestions: &'a [AutofillSuggestion],
) -> Vec<&'a AutofillSuggestion> {
    let Some(kind) = classify_field_name(&field.name) else {
        return Vec::new();
    };
    let out: Vec<&AutofillSuggestion> = suggestions.iter().filter(|s| s.kind == kind).collect();
    if kind == AutofillKind::FullName {
        // Partial name fields ("Spouse Name", "Guardian Name") never take
        // the user's own identity: only a field that asks for the full
        // name does.
        // The last dotted segment is the field's own name.
        let own = name_words(field.name.rsplit('.').next().unwrap_or_default()).concat();
        let asks_full = own == "name" || own.contains("fullname") || own.contains("yourname");
        if !asks_full {
            return Vec::new();
        }
    }
    out
}

/// Map one point of the *unrotated* page — normalized `(u, v)`, `v` from
/// the bottom — into the rendered page's normalized top-left space,
/// applying `quarters` of clockwise `/Rotate`. The exact inverse of
/// `crate::pdf_markup`'s private `unrotate_point`.
fn rotate_point(u: f64, v: f64, quarters: u8) -> (f64, f64) {
    match quarters % 4 {
        0 => (u, 1.0 - v),
        1 => (v, u),
        2 => (1.0 - u, v),
        _ => (1.0 - v, 1.0 - u),
    }
}

/// Convert an AcroForm widget rectangle from unrotated PDF points
/// `(l, b, r, t)` inside the visible page box into the normalized
/// rendered-page space `(x, y, w, h)`, `y` from the top — the space every
/// overlay and the viewer's hit testing uses. Degenerate boxes clamp into
/// the page; a degenerate box returns `None`.
pub fn form_rect_normalized(
    points: (f64, f64, f64, f64),
    visible: (f64, f64, f64, f64),
    quarters: u8,
) -> Option<(f32, f32, f32, f32)> {
    let (pl, pb, pr, pt) = points;
    let (l, b, r, t) = visible;
    if !(pl.is_finite()
        && pb.is_finite()
        && pr.is_finite()
        && pt.is_finite()
        && l.is_finite()
        && b.is_finite()
        && r.is_finite()
        && t.is_finite())
        || l >= r
        || b >= t
        || pl >= pr
        || pb >= pt
    {
        return None;
    }
    let to_normalized = |x: f64, y: f64| -> (f64, f64) {
        let u = ((x - l) / (r - l)).clamp(0.0, 1.0);
        let v = ((y - b) / (t - b)).clamp(0.0, 1.0);
        rotate_point(u, v, quarters)
    };
    let (x0, y0) = to_normalized(pl, pb);
    let (x1, y1) = to_normalized(pr, pt);
    let (left, right) = (x0.min(x1), x0.max(x1));
    let (top, bottom) = (y0.min(y1), y0.max(y1));
    Some((
        left as f32,
        top as f32,
        (right - left) as f32,
        (bottom - top) as f32,
    ))
}

/// Convert a normalized rendered-page rectangle `(x, y, w, h)` — the space
/// flat-form overlays live in — into unrotated PDF points `(l, b, r, t)`
/// inside the visible page box, undoing the page's rotation. Clamps into
/// the box; a degenerate box yields `None`.
pub fn form_rect_in_points(
    rect: (f32, f32, f32, f32),
    visible: (f64, f64, f64, f64),
    quarters: u8,
) -> Option<(f64, f64, f64, f64)> {
    let (l, b, r, t) = visible;
    if !(l.is_finite() && b.is_finite() && r.is_finite() && t.is_finite()) || l >= r || b >= t {
        return None;
    }
    let (x, y, w, h) = (
        f64::from(rect.0),
        f64::from(rect.1),
        f64::from(rect.2),
        f64::from(rect.3),
    );
    let to_points = |nx: f64, ny: f64| -> (f64, f64) {
        let (rx, ry) = match quarters % 4 {
            // Undo the rendered-page mapping back to unrotated normalized
            // bottom-up space, then scale into the visible box.
            0 => (nx, 1.0 - ny),
            1 => (ny, nx),
            2 => (1.0 - nx, ny),
            _ => (1.0 - ny, 1.0 - nx),
        };
        (
            l + rx.clamp(0.0, 1.0) * (r - l),
            b + ry.clamp(0.0, 1.0) * (t - b),
        )
    };
    let (x0, y0) = to_points(x, y);
    let (x1, y1) = to_points(x + w, y + h);
    Some((x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(page: u32, rect: (f32, f32, f32, f32), name: &str, kind: FormFieldKind) -> FormField {
        FormField {
            key: format!("{name}#0"),
            name: name.to_owned(),
            kind,
            page,
            rect,
            value: None,
            is_checked: false,
            options: Vec::new(),
            read_only: false,
        }
    }

    #[test]
    fn tab_order_sorts_by_page_then_reading_order() {
        let fields = vec![
            field(1, (0.5, 0.1, 0.2, 0.02), "second-page", FormFieldKind::Text),
            field(0, (0.6, 0.3, 0.2, 0.02), "right", FormFieldKind::Text),
            field(0, (0.1, 0.1, 0.2, 0.02), "top-left", FormFieldKind::Text),
            field(0, (0.1, 0.46, 0.2, 0.02), "bottom", FormFieldKind::Text),
            field(
                0,
                (0.1, 0.45, 0.2, 0.02),
                "row-two-left",
                FormFieldKind::Text,
            ),
        ];
        let order = tab_order(&fields);
        let names: Vec<&str> = order.iter().map(|&i| fields[i].name.as_str()).collect();
        assert_eq!(
            names,
            vec!["top-left", "right", "row-two-left", "bottom", "second-page"],
            "page order, then rows top-to-bottom, left-to-right in a row"
        );
    }

    #[test]
    fn tab_order_keeps_document_order_for_ties() {
        let fields = vec![
            field(0, (0.5, 0.1, 0.2, 0.02), "a", FormFieldKind::Text),
            field(0, (0.5, 0.1, 0.2, 0.02), "b", FormFieldKind::Text),
        ];
        let order = tab_order(&fields);
        assert_eq!(order, vec![0, 1]);
    }

    #[test]
    fn focus_steps_forward_backward_and_wraps() {
        let fields = vec![
            field(0, (0.1, 0.1, 0.2, 0.02), "a", FormFieldKind::Text),
            field(0, (0.5, 0.1, 0.2, 0.02), "b", FormFieldKind::Text),
            field(0, (0.1, 0.3, 0.2, 0.02), "c", FormFieldKind::Text),
        ];
        let mut focus = FormFieldFocus::beginning(&fields);
        assert_eq!(focus.current(&fields), None, "nothing focused yet");
        assert_eq!(focus.step(1), Some(0), "first Tab reaches the first field");
        assert_eq!(focus.step(1), Some(1));
        assert_eq!(focus.step(1), Some(2));
        assert_eq!(focus.step(1), Some(0), "Tab wraps");
        assert_eq!(focus.step(-1), Some(2), "Shift-Tab wraps backward");
        focus.focus(1);
        assert_eq!(focus.current(&fields).map(|f| f.name.as_str()), Some("b"));
        focus.clear();
        assert_eq!(focus.current(&fields), None);
    }

    #[test]
    fn focus_skips_read_only_fields() {
        let mut locked = field(0, (0.1, 0.1, 0.2, 0.02), "total", FormFieldKind::Text);
        locked.read_only = true;
        let fields = vec![
            locked,
            field(0, (0.1, 0.3, 0.2, 0.02), "b", FormFieldKind::Text),
        ];
        let mut focus = FormFieldFocus::beginning(&fields);
        assert_eq!(focus.step(1), Some(1));
        assert_eq!(focus.step(1), Some(1));
    }

    #[test]
    fn focus_on_an_empty_form_is_inert() {
        let mut focus = FormFieldFocus::beginning(&[]);
        assert_eq!(focus.step(1), None);
        assert_eq!(focus.step(-1), None);
    }

    #[test]
    fn focus_shift_tab_from_nothing_reaches_the_last_field() {
        let fields = vec![
            field(0, (0.1, 0.1, 0.2, 0.02), "a", FormFieldKind::Text),
            field(0, (0.1, 0.3, 0.2, 0.02), "b", FormFieldKind::Text),
        ];
        let mut focus = FormFieldFocus::beginning(&fields);
        assert_eq!(focus.step(-1), Some(1));
    }

    #[test]
    fn value_validity_matches_field_kind_and_options() {
        let text = field(0, (0.1, 0.1, 0.2, 0.02), "name", FormFieldKind::Text);
        let check = field(0, (0.1, 0.1, 0.02, 0.02), "agree", FormFieldKind::CheckBox);
        let radio = field(
            0,
            (0.1, 0.1, 0.02, 0.02),
            "pick",
            FormFieldKind::RadioButton,
        );
        let mut combo = field(0, (0.1, 0.1, 0.2, 0.05), "size", FormFieldKind::ComboBox);
        combo.options = vec!["Small".into(), "Large".into()];
        combo.read_only = true;

        assert!(FormFieldValue::Text("Gerson".into()).is_valid_for(&text));
        assert!(
            !FormFieldValue::Checked(true).is_valid_for(&text),
            "a checkbox write never lands on a text field"
        );
        assert!(FormFieldValue::Checked(true).is_valid_for(&check));
        assert!(FormFieldValue::Checked(false).is_valid_for(&radio));
        assert!(
            !FormFieldValue::Text("x".into()).is_valid_for(&check),
            "text never lands on a checkbox"
        );
        assert!(
            !FormFieldValue::Selection(Some("Small".into())).is_valid_for(&combo),
            "the ReadOnly flag refuses every write"
        );
        combo.read_only = false;
        assert!(FormFieldValue::Selection(Some("Small".into())).is_valid_for(&combo));
        assert!(
            !FormFieldValue::Selection(Some("Huge".into())).is_valid_for(&combo),
            "unknown options refuse"
        );
        assert!(
            FormFieldValue::Selection(None).is_valid_for(&combo),
            "clearing a choice is always legal"
        );
    }

    #[test]
    fn overlays_validate_round_trip_and_move_clamped() {
        assert!(FormFieldOverlay::new((0.1, 0.1, 0.3, 0.02)).is_some());
        assert!(
            FormFieldOverlay::new((0.1, 0.1, 0.001, 0.02)).is_none(),
            "too thin"
        );
        assert!(
            FormFieldOverlay::new((-0.1, 0.1, 0.3, 0.02)).is_none(),
            "off-page"
        );
        assert!(
            FormFieldOverlay::new((0.9, 0.1, 0.3, 0.02)).is_none(),
            "off right edge"
        );
        assert!(FormFieldOverlay::new((0.1, f64::NAN, 0.3, 0.02)).is_none());

        let overlay = FormFieldOverlay::new((0.8, 0.05, 0.1, 0.02))
            .unwrap()
            .moved(0.5, 0.0);
        assert_eq!(overlay.rect.0, 0.9, "the move clamps onto the page");
        let moved = FormFieldOverlay::new((0.1, 0.9, 0.1, 0.02))
            .unwrap()
            .moved(0.0, 0.5);
        assert_eq!(moved.rect.1, 0.98, "clamped at the bottom edge");
    }

    #[test]
    fn field_name_classification_matches_form_vocabulary() {
        assert_eq!(
            classify_field_name("Full Name"),
            Some(AutofillKind::FullName)
        );
        assert_eq!(
            classify_field_name("E-mail Address"),
            Some(AutofillKind::Email)
        );
        assert_eq!(classify_field_name("Email"), Some(AutofillKind::Email));
        assert_eq!(
            classify_field_name("Phone (Mobile)"),
            Some(AutofillKind::Phone)
        );
        assert_eq!(
            classify_field_name("Street Address"),
            Some(AutofillKind::StreetAddress)
        );
        assert_eq!(classify_field_name("City"), Some(AutofillKind::City));
        assert_eq!(
            classify_field_name("State / Province"),
            Some(AutofillKind::State)
        );
        assert_eq!(classify_field_name("ZIP Code"), Some(AutofillKind::Zip));
        assert_eq!(classify_field_name("Postal Code"), Some(AutofillKind::Zip));
        assert_eq!(
            classify_field_name("Company / Organization"),
            Some(AutofillKind::Organization)
        );
        assert_eq!(classify_field_name("Signature Date"), None);
    }

    #[test]
    fn field_names_match_on_words_however_they_are_written() {
        for name in [
            "FullName",
            "full_name",
            "Your-Name",
            "applicant.FullName",
            "Name",
        ] {
            let field = field(0, (0.1, 0.1, 0.2, 0.02), name, FormFieldKind::Text);
            let contact = [AutofillSuggestion {
                kind: AutofillKind::FullName,
                value: "Ada".into(),
            }];
            assert_eq!(suggestions_for_field(&field, &contact).len(), 1, "{name}");
        }
        assert_eq!(classify_field_name("Tel"), Some(AutofillKind::Phone));
        assert_eq!(
            classify_field_name("emailAddress"),
            Some(AutofillKind::Email)
        );
        for name in ["Hotel", "Statement Date", "Capacity", "Estate", "Zipper"] {
            assert_eq!(classify_field_name(name), None, "{name}");
        }
    }

    #[test]
    fn suggestions_match_kind_and_never_guess_a_name() {
        let contact = vec![
            AutofillSuggestion {
                kind: AutofillKind::FullName,
                value: "Ada Lovelace".into(),
            },
            AutofillSuggestion {
                kind: AutofillKind::Email,
                value: "ada@example.invalid".into(),
            },
        ];
        let mut name_field = field(0, (0.1, 0.1, 0.2, 0.02), "Full Name", FormFieldKind::Text);
        let matched = suggestions_for_field(&name_field, &contact);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].value, "Ada Lovelace");

        let mut email_field = field(
            0,
            (0.1, 0.2, 0.2, 0.02),
            "E-mail Address",
            FormFieldKind::Text,
        );
        assert_eq!(
            suggestions_for_field(&email_field, &contact)[0].value,
            "ada@example.invalid"
        );

        // An unmatched personal-name field gets nothing: no guessing from
        // contact parts.
        email_field.name = "Spouse Name".into();
        name_field.name = "Guardian Name".into();
        assert!(suggestions_for_field(&name_field, &contact).is_empty());

        // Unclassifiable fields never see suggestions at all.
        let date_field = field(
            0,
            (0.1, 0.3, 0.2, 0.02),
            "Signature Date",
            FormFieldKind::Text,
        );
        assert!(suggestions_for_field(&date_field, &contact).is_empty());
    }

    #[test]
    fn widget_rects_round_trip_between_points_and_normalized_space() {
        let visible = (0.0, 0.0, 612.0, 792.0);
        // An unrotated widget at 100,600–200,620 points (bottom-up) is
        // x 100/612, y (792-620)/792 from the top.
        let points = (100.0, 600.0, 200.0, 620.0);
        let rect = form_rect_normalized(points, visible, 0).unwrap();
        let (rx, ry, rw, rh) = rect;
        let (ex, ey, ew, eh) = (
            100.0 / 612.0,
            (792.0 - 620.0) / 792.0,
            100.0 / 612.0,
            20.0 / 792.0,
        );
        assert!((rx - ex as f32).abs() < 1e-6);
        assert!((ry - ey as f32).abs() < 1e-6);
        assert!((rw - ew as f32).abs() < 1e-6);
        assert!((rh - eh as f32).abs() < 1e-6);
        // And back again.
        let back = form_rect_in_points(rect, visible, 0).unwrap();
        for (got, want) in [back.0, back.1, back.2, back.3]
            .into_iter()
            .zip([points.0, points.1, points.2, points.3])
        {
            assert!((got - want).abs() < 1e-3, "{got} != {want}");
        }

        // A quarter-turned page remaps the same widget honestly.
        let rotated = form_rect_normalized(points, visible, 1).unwrap();
        let back = form_rect_in_points(rotated, visible, 1).unwrap();
        for (got, want) in [back.0, back.1, back.2, back.3]
            .into_iter()
            .zip([points.0, points.1, points.2, points.3])
        {
            assert!((got - want).abs() < 1e-3, "{got} != {want}");
        }

        // Off-page and degenerate inputs clamp or refuse.
        assert!(form_rect_normalized((-50.0, 0.0, 10.0, 20.0), visible, 0).is_some());
        assert!(form_rect_normalized((0.0, 0.0, 0.0, 20.0), visible, 0).is_none());
        assert!(form_rect_normalized(points, (0.0, 0.0, 612.0, 792.0), 4).is_some());
        assert!(form_rect_in_points((0.0, 0.0, 0.5, 0.5), (0.0, 0.0, 0.0, 0.0), 0).is_none());
    }

    #[test]
    fn read_only_fields_report_uneditable() {
        let mut locked = field(0, (0.1, 0.1, 0.2, 0.02), "computed", FormFieldKind::Text);
        assert!(locked.editable());
        locked.read_only = true;
        assert!(!locked.editable());
    }
}
