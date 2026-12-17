//! Layout Engine
//!
//! Performs CSS box model layout on the DOM tree.
//!
//! Slice B: display block/inline/inline-block/flex/grid/table/none,
//! width/height/min/max with px/%/vh/vw/em/rem/calc/min/max/clamp,
//! margin/padding/border, box-sizing, flex row/column + wrap + gap
//! + justify/align + grow/shrink/basis/order, basic grid tracks,
//! position static/relative/absolute/fixed/sticky + offsets +
//! z-index (paint order in render), overflow clipping/scrollbars,
//! floats (basic), inline line breaking with word wrap, text-align
//! incl. justify, white-space, line-height, form-control sizing,
//! SVG replaced-element sizing, MathML layout (mrow/mfrac/msup/
//! msub/msubsup/msqrt/mroot/mtable), table colspan/rowspan and
//! CSS column widths.
//!
//! Styles are re-cascaded from the current DOM on every layout
//! (see css::Cascade), so JS-created/re-classed elements and
//! `el.style` overrides are honoured on relayout without mod.rs
//! having to re-apply stylesheets.

use alloc::string::String;
use alloc::string::ToString;
use alloc::vec;
use alloc::vec::Vec;

use crate::browser::css::{self, Cascade, ElemCtx, LengthCtx};
use crate::browser::html::{Document, Element, Node};
use crate::browser::BrowserError;
use crate::println;

/// A float's margin box, for float placement / clearance / BFC
/// avoidance. Coordinates depend on context: in
/// `layout_block_children` `x` is relative to the container's
/// content-box left and `y_start`/`y_end` to its border-box top;
/// in `escaping_floats` / inherited lists both are relative to
/// the owning box's border-box origin.

// core has no f32 floor/ceil/round/rem_euclid in this build-std
// config (std-only methods; same reason js.rs/wasm.rs carry
// their own). Truncation clears fractional mantissa bits, so
// it is exact at every magnitude and preserves signed zero.
pub fn trunc_f32(x: f32) -> f32 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let bits = x.to_bits();
    let exp = ((bits >> 23) & 0xff) as i32 - 127;
    if exp < 0 {
        f32::from_bits(bits & (1u32 << 31))
    } else if exp >= 23 {
        x
    } else {
        f32::from_bits(bits & (!0u32 << (23 - exp)))
    }
}
pub fn floor_f32(x: f32) -> f32 {
    let t = trunc_f32(x);
    if t > x { t - 1.0 } else { t }
}
pub fn ceil_f32(x: f32) -> f32 {
    let t = trunc_f32(x);
    if t < x { t + 1.0 } else { t }
}
pub fn round_f32(x: f32) -> f32 {
    // Half away from zero, like f32::round.
    if x >= 0.0 { floor_f32(x + 0.5) } else { ceil_f32(x - 0.5) }
}
pub fn rem_euclid_f32(x: f32, y: f32) -> f32 {
    let r = x % y;
    if r < 0.0 { r + y.abs() } else { r }
}

#[derive(Debug, Clone, Copy)]
pub struct FloatBox {
    pub side: Float,
    /// Margin-box width.
    pub width: f32,
    /// Margin-box left edge.
    pub x: f32,
    pub y_start: f32,
    pub y_end: f32,
}

/// Layout box. `x`/`y` are relative to the parent box's border-box
/// origin; `width`/`height` are the border-box size (margins
/// excluded — parents add them when flowing).
#[derive(Debug)]
pub struct LayoutBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub padding: Edge,
    pub border: Edge,
    pub margin: Edge,
    pub content_width: f32,
    pub content_height: f32,
    pub box_type: BoxType,
    pub children: Vec<LayoutBox>,
    pub text: Option<String>,
    pub styles: LayoutStyles,
    /// Path of the DOM element this box renders (click hit-testing);
    /// text boxes carry their parent element's path.
    pub dom_path: Option<String>,
    pub list_marker: Option<ListMarker>,
    pub is_link: bool,
    pub tag: String,
    /// Decoded image for an <img> box.
    pub image: Option<alloc::sync::Arc<crate::browser::image::Image>>,
    /// Element attributes snapshot (SVG geometry, colspan, …).
    pub attrs: Vec<(String, String)>,
    /// Form control state to paint, for input/select/textarea/button.
    pub control: Option<Control>,
    /// Parsed SVG subtree for an <svg> box.
    pub svg: Option<SvgNode>,
    /// Scrollable overflow extent (total size) and its
    /// minimum offset relative to the padding box (negative
    /// when overflow toward the physical start is scrollable,
    /// e.g. rtl / row-reverse / column-reverse).
    pub scroll_width: f32,
    pub scroll_height: f32,
    pub scroll_min_x: f32,
    pub scroll_min_y: f32,
    /// Classic scrollbar gutter reserved inside the padding
    /// box, [top, right, bottom, left] (also folded into
    /// `padding` so content origin/size account for it).
    pub gutter: [f32; 4],
    /// Used width is definite (specified / forced / block-fill),
    /// for percentage gap resolution against an indefinite size.
    pub width_definite: bool,
    /// Programmatic scroll offset (element.scrollTop/Left set
    /// from script); render shifts descendants by this when
    /// the box is a scroll container.
    pub scroll_top: f32,
    pub scroll_left: f32,
    pub margin_auto_left: bool,
    pub margin_auto_right: bool,
    pub margin_auto_top: bool,
    pub margin_auto_bottom: bool,
    /// Static position (relative to parent border box) recorded
    /// during flow layout for abspos boxes with auto offsets.
    pub static_pos: Option<(f32, f32)>,
    /// Visual offset from position:relative/sticky and
    /// transform:translate. Kept separate from x/y so parent
    /// placement (which sets x/y after laying out the child)
    /// cannot clobber it; render adds it. Note: click
    /// hit-testing in mod.rs uses x/y only, so a relatively
    /// offset box's click target lags its paint by this amount.
    pub visual_dx: f32,
    /// Decorated inline box laid out as an atom: its height is
    /// the font content height, not the line height.
    pub inline_decorated: bool,
    pub visual_dy: f32,
    /// Floats in this box's subtree that belong to an ancestor
    /// BFC (this box does not establish one), relative to this
    /// box's border-box origin. Set by layout_block_children.
    pub escaping_floats: Vec<FloatBox>,
    /// Flex container's own first/last baseline (offset from
    /// border-box top), set by layout_flex per the flexbox
    /// baseline rules; generic first-baseline search is wrong
    /// for wrap-reverse / baseline-aligned lines.
    pub flex_baseline: Option<f32>,
    pub flex_last_baseline: Option<f32>,
    /// Per-line fragment rects when this decorated inline box
    /// was fragmented across lines (empty for atomic layout).
    pub inline_fragments: Vec<InlineFragment>,
    /// Bottom margin edge (relative to this border-box top) of
    /// descendant floats not contained by a BFC here, by side.
    /// Lets clearance in an ancestor see floats nested inside
    /// non-BFC descendants (e.g. multicol clear tests).
    pub float_bottom_left: f32,
    pub float_bottom_right: f32,
    /// Clearance input: bottoms of ancestor floats (relative
    /// to this border-box top) that in-flow content here must
    /// clear, when this box does not establish a BFC.
    pub float_clear_left: f32,
    pub float_clear_right: f32,
    /// Extra x offset for an outside list marker when a left
    /// float shortens the item's first line box: the marker
    /// sits beside the float, not under it, even though the
    /// non-BFC border box underlaps the float.
    pub marker_dx: f32,
    /// Collapsed-border segments for a border-collapse table,
    /// relative to this box's border-box origin; painted by
    /// render above the cells. Empty for other boxes.
    pub collapsed_borders: Vec<CollapsedBorder>,
    /// This table-internal box's own borders are represented
    /// by the table's collapsed segments: do not paint them.
    pub suppress_border_paint: bool,
    /// A table cell's original border styles, saved before
    /// layout_table rewrites them to the winning half-borders
    /// (so a second layout pass resolves conflicts from the
    /// specified borders, not the halves).
    pub collapsed_orig_border: Option<([String; 4], [String; 4], [Option<Color>; 4])>,
    /// Containing block's inline size, when known before this
    /// box is measured: percentage margin/padding resolve
    /// against it (in a vertical writing mode that is the
    /// containing height, not the width).
    pub pct_inline_basis: Option<f32>,
    /// Text box whose vertical-align came from an inline
    /// element it was flattened out of (span.super and the
    /// like), as opposed to anonymous text carrying its
    /// block parent's vertical-align. Flex-item layout must
    /// reset only the latter.
    pub text_va_own: bool,
}

/// One winning collapsed-border segment (CSS2 17.6.2): the
/// border centred on a grid line, already resolved against
/// every candidate on that edge.
#[derive(Debug, Clone)]
pub struct CollapsedBorder {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: Option<Color>,
    pub style: String,
}

impl LayoutBox {
    fn new(tag: &str, box_type: BoxType, styles: LayoutStyles, dom_path: &str) -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            padding: Edge::new(),
            border: Edge::new(),
            margin: Edge::new(),
            content_width: 0.0,
            content_height: 0.0,
            box_type,
            children: Vec::new(),
            text: None,
            styles,
            dom_path: Some(String::from(dom_path)),
            list_marker: None,
            is_link: false,
            tag: String::from(tag),
            image: None,
            attrs: Vec::new(),
            control: None,
            svg: None,
            scroll_width: 0.0,
            scroll_height: 0.0,
            scroll_min_x: 0.0,
            scroll_min_y: 0.0,
            gutter: [0.0; 4],
            width_definite: false,
            scroll_top: 0.0,
            scroll_left: 0.0,
            margin_auto_left: false,
            margin_auto_right: false,
            margin_auto_top: false,
            margin_auto_bottom: false,
            static_pos: None,
            visual_dx: 0.0,
            inline_decorated: false,
            visual_dy: 0.0,
            escaping_floats: Vec::new(),
            flex_baseline: None,
            flex_last_baseline: None,
            inline_fragments: Vec::new(),
            float_bottom_left: 0.0,
            float_bottom_right: 0.0,
            float_clear_left: 0.0,
            float_clear_right: 0.0,
            marker_dx: 0.0,
            collapsed_borders: Vec::new(),
            suppress_border_paint: false,
            collapsed_orig_border: None,
            pct_inline_basis: None,
            text_va_own: false,
        }
    }
    fn clone_box_shallow(&self) -> Self {
        let mut b = LayoutBox::new(
            &self.tag,
            self.box_type,
            self.styles.clone(),
            self.dom_path.as_deref().unwrap_or(""),
        );
        b.attrs = self.attrs.clone();
        b.is_link = self.is_link;
        b.inline_decorated = self.inline_decorated;
        b.text_va_own = self.text_va_own;
        b
    }
    fn clone_box_deep(&self) -> Self {
        let mut b = self.clone_box_shallow();
        b.x = self.x;
        b.y = self.y;
        b.width = self.width;
        b.height = self.height;
        b.padding = self.padding;
        b.border = self.border;
        b.margin = self.margin;
        b.content_width = self.content_width;
        b.content_height = self.content_height;
        b.children = self.children.iter().map(|c| c.clone_box_deep()).collect();
        b.text = self.text.clone();
        b.list_marker = self.list_marker.clone();
        b.marker_dx = self.marker_dx;
        b.image = self.image.clone();
        b.control = self.control.clone();
        b.svg = self.svg.clone();
        b.scroll_width = self.scroll_width;
        b.scroll_height = self.scroll_height;
        b.scroll_min_x = self.scroll_min_x;
        b.scroll_min_y = self.scroll_min_y;
        b.gutter = self.gutter;
        b.width_definite = self.width_definite;
        b.scroll_top = self.scroll_top;
        b.scroll_left = self.scroll_left;
        b.margin_auto_left = self.margin_auto_left;
        b.margin_auto_right = self.margin_auto_right;
        b.margin_auto_top = self.margin_auto_top;
        b.margin_auto_bottom = self.margin_auto_bottom;
        b.static_pos = self.static_pos;
        b.visual_dx = self.visual_dx;
        b.visual_dy = self.visual_dy;
        b.float_bottom_left = self.float_bottom_left;
        b.float_bottom_right = self.float_bottom_right;
        b.pct_inline_basis = self.pct_inline_basis;
        b
    }
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    fn is_out_of_flow(&self) -> bool {
        matches!(self.styles.position, Position::Absolute | Position::Fixed)
    }
    fn is_inline_level(&self) -> bool {
        matches!(
            self.box_type,
            BoxType::Inline | BoxType::InlineBlock | BoxType::InlineFlex | BoxType::InlineGrid
                | BoxType::InlineTable
        ) || self.text.is_some()
    }
}

/// Form control painting state.
#[derive(Debug, Clone)]
pub struct Control {
    /// input type / "select" / "textarea" / "button".
    pub kind: String,
    pub value: String,
    pub placeholder: String,
    pub checked: bool,
    pub disabled: bool,
    pub options: Vec<String>,
}

/// Parsed SVG element subtree.
#[derive(Debug, Clone)]
pub struct SvgNode {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<SvgNode>,
    pub text: String,
    /// Cascaded declarations for this SVG element (fill/stroke/…).
    pub styles: Vec<(String, String)>,
}

impl SvgNode {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    pub fn style(&self, name: &str) -> Option<&str> {
        self.styles
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .or_else(|| self.attr(name))
    }
}

/// Marker drawn before a list item
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListMarker {
    Bullet,
    Number(u32),
    /// ::marker content / list-style-type text (colour from
    /// ::marker styles when set).
    Text(String, Option<Color>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxType {
    Block,
    Inline,
    InlineBlock,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    Table,
    InlineTable,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    Visible,
    Hidden,
    Scroll,
    Auto,
    /// overflow: clip — clips without a scroll container and
    /// without forcing the other axis to compute to auto.
    Clip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    Nowrap,
    Pre,
    PreWrap,
    PreLine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexDirection {
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WritingMode {
    HorizontalTb,
    VerticalRl,
    VerticalLr,
    SidewaysRl,
    SidewaysLr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Justify {
    Start,
    End,
    FlexStart,
    FlexEnd,
    Left,
    Right,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
    Stretch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Stretch,
    Start,
    End,
    FlexStart,
    FlexEnd,
    Center,
    Baseline,
    LastBaseline,
    SelfStart,
    SelfEnd,
    Left,
    Right,
}

/// Is the item's own start side, along the container's cross
/// axis, the physical cross-end side (right when the cross
/// axis is horizontal, bottom when vertical)?
fn item_start_is_end(item: &LayoutBox, row: bool) -> bool {
    use WritingMode::*;
    let rtl = item.styles.direction_rtl;
    if row {
        // Cross axis vertical: horizontal items start at their
        // block-start (top); vertical items at inline-start
        // (bottom when rtl, or ltr in sideways-lr).
        match item.styles.writing_mode {
            HorizontalTb => false,
            VerticalRl | VerticalLr | SidewaysRl => rtl,
            SidewaysLr => !rtl,
        }
    } else {
        // Cross axis horizontal: horizontal items start at
        // inline-start (right when rtl); vertical items at
        // block-start (right in *-rl modes).
        match item.styles.writing_mode {
            HorizontalTb => rtl,
            VerticalRl | SidewaysRl => true,
            VerticalLr | SidewaysLr => false,
        }
    }
}

/// Resolve self-start/self-end against the item's own writing
/// mode and direction along the container's cross axis.
/// (Start/End here are the physical cross start/end sides;
/// intrinsic-sizing callers only test for Stretch/Baseline.)
fn resolve_align(item: &LayoutBox, align: Align, row: bool) -> Align {
    if !matches!(align, Align::SelfStart | Align::SelfEnd) {
        return align;
    }
    match (align, item_start_is_end(item, row)) {
        (Align::SelfStart, false) | (Align::SelfEnd, true) => Align::Start,
        _ => Align::End,
    }
}

/// Resolve a flex item's cross alignment to a physical side:
/// Start = flush with the line's physical cross-start edge
/// (left/top), End = flush with its physical cross-end edge.
/// flex-start/end follow cross-start (writing-mode side,
/// swapped by wrap-reverse); start/end follow the logical
/// start side (writing-mode only); self-start/end follow the
/// item's own start side.
fn resolve_flex_align(
    item: &LayoutBox,
    align: Align,
    row: bool,
    cross_reverse: bool,
    cross_start_is_end: bool,
    logical_row: bool,
) -> Align {
    if align == Align::Baseline || align == Align::LastBaseline {
        // Baseline alignment applies on a vertical cross
        // axis (physical row) for items parallel to the
        // container, and on a horizontal cross axis in a
        // logical row container (vertical writing mode).
        // Orthogonal items and logical column containers
        // with a horizontal cross axis behave as flex-start.
        if row && item.styles.is_vertical() != logical_row {
            return align;
        }
        if !row {
            // Logical row: cross-axis baseline alignment.
            // Logical column: baseline-aligned items align
            // their cross-start margin edges as a group
            // (see placement).
            return align;
        }
        return if cross_reverse { Align::End } else { Align::Start };
    }
    let at_end = match align {
        Align::FlexStart => cross_reverse,
        Align::FlexEnd => !cross_reverse,
        Align::Start => cross_start_is_end,
        Align::End => !cross_start_is_end,
        Align::SelfStart => item_start_is_end(item, row),
        Align::SelfEnd => !item_start_is_end(item, row),
        // left/right are physical on a horizontal cross
        // axis. On a vertical cross axis they behave as
        // start/end when it is the inline axis (logical
        // column container), and both as start when it is
        // the block axis (logical row container).
        Align::Left => row && cross_start_is_end,
        Align::Right if !row => true,
        Align::Right if logical_row => cross_start_is_end,
        Align::Right => !cross_start_is_end,
        other => return other,
    };
    if at_end { Align::End } else { Align::Start }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerticalAlign {
    Baseline,
    Top,
    Middle,
    Bottom,
    Sub,
    Super,
    TextTop,
    TextBottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Float {
    None,
    Left,
    Right,
}

/// Edge values (padding, border, margin)
#[derive(Debug, Clone, Copy)]
pub struct Edge {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Edge {
    pub fn new() -> Self {
        Self { top: 0.0, right: 0.0, bottom: 0.0, left: 0.0 }
    }
    pub fn uniform(value: f32) -> Self {
        Self { top: value, right: value, bottom: value, left: value }
    }
    pub fn horizontal(&self) -> f32 {
        self.left + self.right
    }
    pub fn vertical(&self) -> f32 {
        self.top + self.bottom
    }
}

/// Color with alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub fn black() -> Self {
        Self { r: 0, g: 0, b: 0, a: 255 }
    }
    pub fn white() -> Self {
        Self { r: 255, g: 255, b: 255, a: 255 }
    }
    pub fn gray() -> Self {
        Self { r: 128, g: 128, b: 128, a: 255 }
    }
    pub fn from_css(c: css::Color) -> Self {
        Self { r: c.r, g: c.g, b: c.b, a: c.a }
    }
}

/// One gradient colour stop. Position is a fraction of the
/// gradient line (linear/conic) or ending shape (radial), or a
/// raw length resolved against that line at paint time.
#[derive(Debug, Clone)]
pub struct GradStop {
    pub color: Color,
    pub pos: Option<GradPos>,
}

#[derive(Debug, Clone)]
pub enum GradPos {
    Fraction(f32),
    Length(String),
}

#[derive(Debug, Clone)]
pub struct Gradient {
    pub from: Color,
    pub to: Color,
    /// CSS angle: 0deg = to top, 90deg = to right, 180 = to bottom.
    pub angle: f32,
    pub stops: Vec<GradStop>,
    pub repeating: bool,
    /// "to top right" etc: (sign dx, sign dy); the angle then
    /// depends on the box aspect ratio (magic corners).
    pub corner: Option<(f32, f32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadialSize {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    FarthestCorner,
}

#[derive(Debug, Clone)]
pub struct RadialGradient {
    pub stops: Vec<GradStop>,
    pub repeating: bool,
    pub circle: bool,
    pub size: RadialSize,
    /// Explicit radii (raw lengths/%), overriding `size`.
    pub radii: Option<(String, Option<String>)>,
    pub pos: (BgPos, BgPos),
}

#[derive(Debug, Clone)]
pub struct ConicGradient {
    pub stops: Vec<GradStop>,
    pub repeating: bool,
    /// Starting angle, CSS degrees (0 = up, clockwise).
    pub from_angle: f32,
    pub pos: (BgPos, BgPos),
}

/// Background position component. Fraction = percentage
/// (image alignment for background-position, a point for
/// gradient centres); Length = offset from the start edge;
/// FromEnd = offset from the end edge (`right 10px`).
#[derive(Debug, Clone)]
pub enum BgPos {
    Fraction(f32),
    Length(String),
    FromEnd(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BgRepeat {
    Repeat,
    NoRepeat,
    Space,
    Round,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BgBox {
    Border,
    Padding,
    Content,
    Text,
}

#[derive(Debug, Clone)]
pub enum BgSize {
    Auto,
    Cover,
    Contain,
    /// (width, height); None component = auto.
    Explicit(Option<String>, Option<String>),
}

#[derive(Debug, Clone)]
pub enum BgImage {
    None,
    Linear(Gradient),
    Radial(RadialGradient),
    Conic(ConicGradient),
    /// url(...) image; decoded only for data: URLs (layout has
    /// no fetch), None paints nothing.
    Url(Option<alloc::sync::Arc<crate::browser::image::Image>>),
}

#[derive(Debug, Clone)]
pub struct BgLayer {
    pub image: BgImage,
    pub size: BgSize,
    pub position: (BgPos, BgPos),
    pub repeat: (BgRepeat, BgRepeat),
    pub clip: BgBox,
    pub origin: BgBox,
}

impl BgLayer {
    fn new(image: BgImage) -> Self {
        Self {
            image,
            size: BgSize::Auto,
            position: (BgPos::Fraction(0.0), BgPos::Fraction(0.0)),
            repeat: (BgRepeat::Repeat, BgRepeat::Repeat),
            clip: BgBox::Border,
            origin: BgBox::Padding,
        }
    }
    pub fn has_image(&self) -> bool {
        !matches!(self.image, BgImage::None)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Shadow {
    pub dx: f32,
    pub dy: f32,
    pub blur: f32,
    pub color: Color,
    pub inset: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Transform {
    pub tx: Option<String>,
    pub ty: Option<String>,
    pub sx: f32,
    pub sy: f32,
    pub rotate: f32,
    /// transform-origin as fractions of the border box
    /// (CSS default 50% 50%; "top left" = (0,0)).
    pub origin_x: f32,
    pub origin_y: f32,
}

impl Transform {
    fn identity() -> Self {
        Self { tx: None, ty: None, sx: 1.0, sy: 1.0, rotate: 0.0, origin_x: 0.5, origin_y: 0.5 }
    }
    pub fn is_identity(&self) -> bool {
        self.tx.is_none() && self.ty.is_none() && self.sx == 1.0 && self.sy == 1.0 && self.rotate == 0.0
    }
}

/// Computed layout styles. Length-valued properties that depend on
/// the containing block are kept as raw strings and resolved during
/// layout via css::eval_length.
#[derive(Debug, Clone)]
pub struct LayoutStyles {
    pub display: BoxType,
    pub position: Position,
    pub top: Option<String>,
    pub right: Option<String>,
    pub bottom: Option<String>,
    pub left: Option<String>,
    pub width: Option<String>,
    pub height: Option<String>,
    pub min_width: Option<String>,
    pub max_width: Option<String>,
    pub min_height: Option<String>,
    pub max_height: Option<String>,
    /// [top, right, bottom, left] raw lengths ("auto" allowed for margin).
    pub margin: [String; 4],
    pub padding: [String; 4],
    pub border_width: [String; 4],
    pub border_color: [Option<Color>; 4],
    pub border_style: [String; 4],
    pub border_radius: Option<String>,
    pub box_sizing_border: bool,
    pub background_color: Option<Color>,
    /// Background image layers, first on top.
    pub background_layers: Vec<BgLayer>,
    pub color: Option<Color>,
    pub font_size: f32,
    pub font_weight: FontWeight,
    pub font_style_italic: bool,
    pub font_family: String,
    pub text_align: TextAlign,
    /// Line height: factor of font-size, or raw length.
    pub line_height_factor: Option<f32>,
    pub line_height_len: Option<String>,
    pub white_space: WhiteSpace,
    pub visibility_hidden: bool,
    pub opacity: f32,
    pub z_index: i32,
    pub z_auto: bool,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub flex_direction: FlexDirection,
    pub writing_mode: WritingMode,
    pub direction_rtl: bool,
    /// unicode-bidi: bidi-override (or <bdo>): lay out
    /// strictly in `direction_rtl`, no weak/neutral rules.
    pub bidi_override: bool,
    pub flex_wrap: bool,
    pub flex_wrap_reverse: bool,
    pub flex_wrap_balance: bool,
    /// flex-line-count: minimum line count when balancing.
    pub flex_line_count: Option<usize>,
    /// display: -webkit-box (old flexbox: no wrapping).
    pub webkit_box: bool,
    pub visibility_collapse: bool,
    /// visibility:collapse specified on this box itself (not
    /// inherited from a collapsed row/section): only that
    /// collapses the box's column in a table.
    pub visibility_collapse_specified: bool,
    pub justify_content: Justify,
    pub justify_content_safe: bool,
    pub align_items: Align,
    pub align_items_safe: bool,
    pub align_self: Option<Align>,
    pub align_self_safe: bool,
    pub align_content: Justify,
    pub align_content_safe: bool,
    pub row_gap: Option<String>,
    pub column_gap: Option<String>,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: Option<String>,
    pub order: i32,
    pub grid_template_columns: Option<String>,
    pub grid_template_rows: Option<String>,
    pub grid_auto_columns: Option<String>,
    pub grid_auto_rows: Option<String>,
    pub grid_column: Option<String>,
    pub grid_row: Option<String>,
    pub transform: Transform,
    pub text_underline: bool,
    pub text_strike: bool,
    pub vertical_align: VerticalAlign,
    /// vertical-align: <length>|<percentage> (raise above baseline).
    pub vertical_align_len: Option<String>,
    /// text-indent: <length>|<percentage> (inherited).
    pub text_indent: Option<String>,
    pub text_align_last: Option<String>,
    pub float: Float,
    pub clear: String,
    pub list_style_none: bool,
    pub list_style_type: String,
    pub list_style_inside: bool,
    pub list_item: bool,
    pub letter_spacing: f32,
    pub text_overflow_ellipsis: bool,
    pub break_word: bool,
    pub aspect_ratio: Option<f32>,
    pub box_shadow: Option<Shadow>,
    pub border_collapse: bool,
    pub border_spacing: f32,
    pub object_fit_cover: bool,
    /// table-layout: fixed (column widths from <col>/first row,
    /// table width is the sum of columns, may overflow).
    pub table_layout_fixed: bool,
    pub table_cell: bool,
    /// Cell in a table whose overflow clips: the table
    /// wrapper is a BFC, so child margins do not collapse
    /// through the cell.
    pub table_cell_bfc: bool,
    pub table_row: bool,
    pub table_caption: bool,
    /// display: table-row-group/header-group/footer-group
    /// (or thead/tbody/tfoot): a table section, wherever it
    /// appears — a stray section gets an anonymous table.
    pub table_section: bool,
    /// caption-side: bottom (inherited).
    pub caption_bottom: bool,
    pub display_contents: bool,
    /// cellpadding attribute of an ancestor table.
    pub cell_padding: Option<f32>,
    /// display: flow-root (block box establishing a BFC).
    pub flow_root: bool,
    /// `content` value (generated content on ::before/::after).
    pub content: Option<String>,
    pub counter_reset: Option<String>,
    pub counter_increment: Option<String>,
    pub counter_set: Option<String>,
    /// `quotes` pairs (open, close) by nesting level; empty =
    /// auto (language default), `none` = empty strings.
    pub quotes: Vec<(String, String)>,
    pub quotes_none: bool,
    /// Multi-column layout.
    pub column_count: Option<u32>,
    pub column_width: Option<String>,
    pub column_fill_auto: bool,
    pub column_span_all: bool,
    pub column_rule_width: Option<String>,
    pub column_rule_style: String,
    pub column_rule_color: Option<Color>,
    pub break_inside_avoid: bool,
    pub break_before: String,
    pub break_after: String,
    /// text-orientation: upright (vertical text glyphs upright).
    pub text_orientation_upright: bool,
    /// text-orientation: sideways.
    pub text_orientation_sideways: bool,
    /// clip: rect(top, right, bottom, left); None side = auto.
    pub clip_rect: Option<[Option<String>; 4]>,
    /// Display was inline-level before abspos/float
    /// blockification (static position is inline-level).
    pub was_inline: bool,
}

impl LayoutStyles {
    pub fn default() -> Self {
        Self {
            display: BoxType::Block,
            position: Position::Static,
            top: None,
            right: None,
            bottom: None,
            left: None,
            width: None,
            height: None,
            min_width: None,
            max_width: None,
            min_height: None,
            max_height: None,
            margin: [String::from("0"), String::from("0"), String::from("0"), String::from("0")],
            padding: [String::from("0"), String::from("0"), String::from("0"), String::from("0")],
            border_width: [String::from("0"), String::from("0"), String::from("0"), String::from("0")],
            border_color: [None, None, None, None],
            border_style: [String::new(), String::new(), String::new(), String::new()],
            border_radius: None,
            box_sizing_border: false,
            background_color: None,
            background_layers: Vec::new(),
            color: Some(Color::black()),
            font_size: 16.0,
            font_weight: FontWeight::Normal,
            font_style_italic: false,
            font_family: String::new(),
            text_align: TextAlign::Start,
            line_height_factor: None,
            line_height_len: None,
            white_space: WhiteSpace::Normal,
            visibility_hidden: false,
            opacity: 1.0,
            z_index: 0,
            z_auto: true,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            flex_direction: FlexDirection::Row,
            writing_mode: WritingMode::HorizontalTb,
            direction_rtl: false,
            bidi_override: false,
            flex_wrap: false,
            flex_wrap_reverse: false,
            flex_wrap_balance: false,
            flex_line_count: None,
            webkit_box: false,
            visibility_collapse: false,
            visibility_collapse_specified: false,
            justify_content: Justify::FlexStart,
            justify_content_safe: false,
            align_items: Align::Stretch,
            align_items_safe: false,
            align_self: None,
            align_self_safe: false,
            align_content: Justify::Stretch,
            align_content_safe: false,
            row_gap: None,
            column_gap: None,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: None,
            order: 0,
            grid_template_columns: None,
            grid_template_rows: None,
            grid_auto_columns: None,
            grid_auto_rows: None,
            grid_column: None,
            grid_row: None,
            transform: Transform::identity(),
            text_underline: false,
            text_strike: false,
            vertical_align: VerticalAlign::Baseline,
            vertical_align_len: None,
            text_indent: None,
            text_align_last: None,
            float: Float::None,
            clear: String::new(),
            list_style_none: false,
            list_style_type: String::new(),
            list_style_inside: false,
            list_item: false,
            letter_spacing: 0.0,
            text_overflow_ellipsis: false,
            break_word: false,
            aspect_ratio: None,
            box_shadow: None,
            border_collapse: false,
            border_spacing: 0.0,
            object_fit_cover: false,
            table_layout_fixed: false,
            table_cell: false,
            table_cell_bfc: false,
            table_row: false,
            table_caption: false,
            table_section: false,
            caption_bottom: false,
            display_contents: false,
            cell_padding: None,
            flow_root: false,
            content: None,
            counter_reset: None,
            counter_increment: None,
            counter_set: None,
            quotes: Vec::new(),
            quotes_none: false,
            column_count: None,
            column_width: None,
            column_fill_auto: false,
            column_span_all: false,
            column_rule_width: None,
            column_rule_style: String::new(),
            column_rule_color: None,
            break_inside_avoid: false,
            break_before: String::new(),
            break_after: String::new(),
            text_orientation_upright: false,
            text_orientation_sideways: false,
            clip_rect: None,
            was_inline: false,
        }
    }
    /// Inheritable properties from the parent; everything else fresh.
    fn inherited_from(parent: &LayoutStyles) -> Self {
        let mut s = Self::default();
        s.color = parent.color;
        s.font_size = parent.font_size;
        s.font_weight = parent.font_weight;
        s.font_style_italic = parent.font_style_italic;
        s.font_family = parent.font_family.clone();
        s.text_align = parent.text_align;
        s.line_height_factor = parent.line_height_factor;
        s.line_height_len = parent.line_height_len.clone();
        s.white_space = parent.white_space;
        s.break_word = parent.break_word;
        s.visibility_hidden = parent.visibility_hidden;
        s.visibility_collapse = parent.visibility_collapse;
        s.letter_spacing = parent.letter_spacing;
        s.list_style_none = parent.list_style_none;
        s.list_style_type = parent.list_style_type.clone();
        s.list_style_inside = parent.list_style_inside;
        s.quotes = parent.quotes.clone();
        s.quotes_none = parent.quotes_none;
        s.text_orientation_upright = parent.text_orientation_upright;
        s.text_orientation_sideways = parent.text_orientation_sideways;
        s.border_collapse = parent.border_collapse;
        s.border_spacing = parent.border_spacing;
        s.cell_padding = parent.cell_padding;
        s.writing_mode = parent.writing_mode;
        s.direction_rtl = parent.direction_rtl;
        s.text_indent = parent.text_indent.clone();
        s.text_align_last = parent.text_align_last.clone();
        s
    }
    pub fn is_multicol(&self) -> bool {
        self.column_count.is_some() || self.column_width.is_some()
    }
    pub fn is_vertical(&self) -> bool {
        !matches!(self.writing_mode, WritingMode::HorizontalTb)
    }
    /// Block progression right-to-left (vertical-rl/sideways-rl).
    pub fn block_rtl(&self) -> bool {
        matches!(self.writing_mode, WritingMode::VerticalRl | WritingMode::SidewaysRl)
    }
    /// Inline progression bottom-to-top.
    pub fn inline_bottom_to_top(&self) -> bool {
        match self.writing_mode {
            WritingMode::SidewaysLr => !self.direction_rtl,
            WritingMode::HorizontalTb => false,
            _ => self.direction_rtl,
        }
    }
    /// First gradient layer's first stop (canvas propagation).
    pub fn background_first_color(&self) -> Option<Color> {
        for layer in &self.background_layers {
            match &layer.image {
                BgImage::Linear(g) => return Some(g.from),
                BgImage::Radial(g) => {
                    if let Some(s) = g.stops.first() {
                        return Some(s.color);
                    }
                }
                BgImage::Conic(g) => {
                    if let Some(s) = g.stops.first() {
                        return Some(s.color);
                    }
                }
                _ => {}
            }
        }
        None
    }
    pub fn line_height(&self, ctx: &Ctx) -> f32 {
        if let Some(len) = &self.line_height_len {
            if let Some(v) = eval(len, self.font_size, self.font_size, ctx) {
                return v.max(0.0);
            }
        }
        self.font_size * self.line_height_factor
            .unwrap_or_else(|| font_normal_lh_factor(self))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontWeight {
    Normal,
    Bold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
    Justify,
    /// Logical start/end: resolved against direction at
    /// layout time (start = left in LTR, right in RTL).
    Start,
    End,
}

pub struct LayoutTree {
    pub root: LayoutBox,
    pub viewport_width: f32,
    pub viewport_height: f32,
}

/// Layout-wide context.
#[derive(Clone, Copy)]
pub struct Ctx {
    pub vw: f32,
    pub vh: f32,
    pub root_font: f32,
    /// Quirks mode (missing/legacy doctype): percentage
    /// heights resolve against the nearest ancestor with a
    /// definite height instead of computing to auto.
    pub quirks: bool,
}

fn eval(value: &str, basis: f32, font_size: f32, ctx: &Ctx) -> Option<f32> {
    css::eval_length(
        value,
        &LengthCtx {
            percent_basis: basis,
            font_size,
            root_font_size: ctx.root_font,
            viewport_width: ctx.vw,
            viewport_height: ctx.vh,
        },
    )
}

/// Perform layout on document. Re-cascades styles from the current
/// DOM every call (JS-created/re-classed elements, inline styles,
/// el.style overrides all honoured).
pub fn layout(
    document: &Document,
    viewport_width: u32,
    viewport_height: u32,
) -> Result<LayoutTree, BrowserError> {
    let vw = viewport_width as f32;
    let vh = viewport_height as f32;
    let cascade = Cascade::from_document(document, vw, vh);
    let mut root_styles = LayoutStyles::default();
    root_styles.font_size *= crate::platform::text_scale() as f32;
    let quirks = match &document.doctype {
        None => true,
        Some(dt) => {
            let low = dt.to_ascii_lowercase();
            let low = low.trim();
            // Stored doctype content includes the DOCTYPE keyword.
            let low = low.strip_prefix("doctype").map(|r| r.trim()).unwrap_or(low);
            if !low.starts_with("html") {
                true
            } else if low.contains("public") {
                // HTML 4.01 strict / XHTML doctypes are
                // standards mode; transitional/frameset and
                // older public ids are quirks (limited-quirks
                // treated as standards for height purposes
                // only when a system id is present).
                !(low.contains("html 4.01//")
                    || low.contains("xhtml 1.0 strict")
                    || low.contains("xhtml 1.1")
                    || ((low.contains("transitional") || low.contains("frameset"))
                        && low.contains("http")))
            } else {
                false
            }
        }
    };
    let ctx = Ctx { vw, vh, root_font: root_styles.font_size, quirks };
    let root_ctx = ElemCtx::root(&document.root);
    let mut ancestors: Vec<ElemCtx> = Vec::new();
    let mut vars: Vec<(String, String)> = Vec::new();
    let mut counters: Vec<(String, i32, usize)> = Vec::new();
    let mut quote_depth = 0usize;
    let mut root_box = build_layout_tree(
        &document.root,
        &root_styles,
        "",
        &cascade,
        &mut ancestors,
        root_ctx,
        &mut vars,
        &mut counters,
        &mut quote_depth,
        &ctx,
        false,
    );
    let containing = Dimensions {
        width: vw,
        height: Some(vh),
        forced_width: None,
        forced_height: None,
        shrink: false,
        indefinite_height: false,
                    pct_max_only: false,
    };
    let abs_cb = AbsCb { x: 0.0, y: 0.0, width: vw, height: vh, rtl: root_box.styles.direction_rtl };
    // Overflow propagation: when the root element's overflow is
    // visible, the body's overflow propagates to the viewport
    // and the body itself computes to visible (no clipping or
    // scrollbar on the body box). Per axis.
    if root_box.tag == "html" {
        // The root element's own overflow propagates to the
        // viewport: the root box itself computes to visible
        // (scroll/auto keep the current behaviour so a root
        // scrollbar still paints on the root box). The body's
        // overflow propagates only when the root's own overflow
        // is visible (before propagation), per axis.
        let (root_x, root_y) = (root_box.styles.overflow_x, root_box.styles.overflow_y);
        for axis in [&mut root_box.styles.overflow_x, &mut root_box.styles.overflow_y] {
            if matches!(axis, Overflow::Hidden | Overflow::Clip) {
                *axis = Overflow::Visible;
            }
        }
        for child in &mut root_box.children {
            if child.tag == "body" {
                if root_x == Overflow::Visible {
                    child.styles.overflow_x = Overflow::Visible;
                }
                if root_y == Overflow::Visible {
                    child.styles.overflow_y = Overflow::Visible;
                }
            }
        }
    }
    fixup_table_boxes(&mut root_box);
    split_block_in_inline(&mut root_box);
    // The root element establishes a BFC. 'clear' does not
    // apply to it, but 'float' does: a floated root shrink-wraps
    // and sits against the corresponding viewport edge.
    root_box.styles.flow_root = true;
    root_box.styles.clear = String::new();
    root_box.x = 0.0;
    root_box.y = 0.0;
    // The root border box sits at its margins; abspos
    // descendants are placed against the initial containing
    // block in absolute coordinates, so the provisional
    // absolute origin passed down must already include the
    // root margins (otherwise top:0 abspos boxes shift by
    // the root margin when the root box is offset).
    let root_abs = (
        eval(&root_box.styles.margin[3], vw, root_box.styles.font_size, &ctx)
            .unwrap_or(0.0),
        eval(&root_box.styles.margin[0], vw, root_box.styles.font_size, &ctx)
            .unwrap_or(0.0),
    );
    calculate_layout(&mut root_box, &containing, &ctx, abs_cb, root_abs, &[]);
    root_box.x = match root_box.styles.float {
        Float::Right => (vw - root_box.width - root_box.margin.right).max(0.0),
        Float::Left => root_box.margin.left,
        Float::None => root_box.margin.left,
    };
    root_box.y = root_box.margin.top;
    let (root_x, root_y) = (root_box.x, root_box.y);
    fix_safe_static_positions(&mut root_box, root_x, root_y, (0.0, 0.0, vw, vh), (0.0, 0.0, vw, vh));
    Ok(LayoutTree { root: root_box, viewport_width: vw, viewport_height: vh })
}

#[derive(Clone, Copy)]
struct Dimensions {
    width: f32,
    /// Definite containing height, if any (for % heights).
    height: Option<f32>,
    /// Forced border-box width (flex/grid/table/stretch).
    forced_width: Option<f32>,
    forced_height: Option<f32>,
    /// Shrink-to-fit instead of filling the containing width.
    shrink: bool,
    /// Used height is forced / specified main size is
    /// overridden, but the height is indefinite for
    /// percentage-height descendants (flex-basis: content,
    /// indefinite percentage basis, max-height shrink).
    indefinite_height: bool,
    /// Containing height is a max-height basis only: it
    /// resolves percentage max-height, not percentage height.
    pct_max_only: bool,
}

impl Dimensions {
    fn child(width: f32, height: Option<f32>) -> Self {
        Self { width, height, forced_width: None, forced_height: None, shrink: false, indefinite_height: false, pct_max_only: false }
    }
    fn shrink(width: f32, height: Option<f32>) -> Self {
        Self { width, height, forced_width: None, forced_height: None, shrink: true, indefinite_height: false, pct_max_only: false }
    }
}

/// Containing block for absolutely positioned descendants
/// (padding box of nearest positioned ancestor, absolute coords).
#[derive(Clone, Copy)]
struct AbsCb {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    /// Direction of the containing-block element (over-constrained
    /// abspos offsets ignore right in LTR, left in RTL).
    rtl: bool,
}

// ---------------------------------------------------------------------
// Tree building + style computation
// ---------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
/// An inline box whose vertical-align is not baseline/sub/super
/// and which contains element children must stay a box: flattening
/// it would apply the alignment to each child separately instead
/// of to the group (anonymous-inline-inherit-001), and a length
/// alignment on a subtree would be lost entirely.
fn va_atomic_needed(b: &LayoutBox) -> bool {
    (b.styles.vertical_align_len.is_some()
        || !matches!(
            b.styles.vertical_align,
            VerticalAlign::Baseline | VerticalAlign::Sub | VerticalAlign::Super
        ))
        && b.children.iter().any(|c| c.text.is_none() && c.box_type != BoxType::None)
}

fn build_layout_tree<'a>(
    element: &'a Element,
    inherited: &LayoutStyles,
    dom_path: &str,
    cascade: &Cascade,
    ancestors: &mut Vec<ElemCtx<'a>>,
    ctx_elem: ElemCtx<'a>,
    vars: &mut Vec<(String, String)>,
    counters: &mut Vec<(String, i32, usize)>,
    quote_depth: &mut usize,
    ctx: &Ctx,
    in_link: bool,
) -> LayoutBox {
    let decls = cascade.declarations_for(ancestors, &ctx_elem, vars);
    // Custom properties declared here inherit to children.
    let vars_mark = vars.len();
    for (prop, value) in &decls {
        if prop.starts_with("--") {
            vars.push((prop.clone(), value.clone()));
        }
    }
    let styles = compute_styles(element, inherited, &decls, ctx);
    let box_type = styles.display;
    let mut layout_box = LayoutBox::new(&element.tag, box_type, styles, dom_path);
    layout_box.attrs = element.attributes.clone();
    // Script-set scroll offsets ride in computed_styles under
    // private keys (the cascade ignores unknown properties).
    for (k, v) in &element.computed_styles {
        match k.as_str() {
            "__scroll_top" => layout_box.scroll_top = v.parse().unwrap_or(0.0),
            "__scroll_left" => layout_box.scroll_left = v.parse().unwrap_or(0.0),
            _ => {}
        }
    }
    layout_box.image = element.image.clone();
    // content: url(data:...) on an element makes it a
    // replaced box: its children (and pseudos) are not
    // generated, the image is its content.
    if layout_box.image.is_none() {
        if let Some(img) = content_image(&layout_box.styles) {
            layout_box.image = Some(img);
            layout_box.is_link = in_link || element.tag == "a";
            if box_type != BoxType::None {
                apply_counters(&layout_box.styles, counters, ancestors.len());
            }
            vars.truncate(vars_mark);
            return layout_box;
        }
    }
    layout_box.is_link = in_link || element.tag == "a";

    if box_type == BoxType::None {
        vars.truncate(vars_mark);
        return layout_box;
    }
    let depth = ancestors.len();
    apply_counters(&layout_box.styles, counters, depth);

    // Replaced / control elements: no laid-out children.
    match element.tag.as_str() {
        "svg" => {
            layout_box.svg = Some(build_svg(element, cascade, ancestors, ctx_elem, vars));
            counters.retain(|(_, _, d)| *d <= depth);
            vars.truncate(vars_mark);
            return layout_box;
        }
        "input" => {
            let kind = element.get_attr("type").unwrap_or("text").to_ascii_lowercase();
            layout_box.control = Some(Control {
                value: element.get_attr("value").unwrap_or("").to_string(),
                placeholder: element.get_attr("placeholder").unwrap_or("").to_string(),
                checked: element.get_attr("checked").is_some(),
                disabled: element.get_attr("disabled").is_some(),
                options: Vec::new(),
                kind,
            });
            counters.retain(|(_, _, d)| *d <= depth);
            vars.truncate(vars_mark);
            return layout_box;
        }
        "select" => {
            let mut options = Vec::new();
            let mut selected: Option<String> = None;
            fn collect(elem: &Element, options: &mut Vec<String>, selected: &mut Option<String>) {
                for child in &elem.children {
                    if let Node::Element(e) = child {
                        if e.tag == "option" {
                            let text = text_content(e);
                            let label = e.get_attr("label").map(|s| s.to_string()).unwrap_or(text);
                            if e.get_attr("selected").is_some() {
                                *selected = Some(label.clone());
                            }
                            options.push(label);
                        } else {
                            collect(e, options, selected);
                        }
                    }
                }
            }
            collect(element, &mut options, &mut selected);
            let value = selected
                .or_else(|| element.get_attr("value").map(|s| s.to_string()))
                .or_else(|| options.first().cloned())
                .unwrap_or_default();
            layout_box.control = Some(Control {
                kind: String::from("select"),
                value,
                placeholder: String::new(),
                checked: false,
                disabled: element.get_attr("disabled").is_some(),
                options,
            });
            counters.retain(|(_, _, d)| *d <= depth);
            vars.truncate(vars_mark);
            return layout_box;
        }
        "textarea" => {
            let value = element
                .get_attr("value")
                .map(|s| s.to_string())
                .unwrap_or_else(|| text_content(element));
            layout_box.control = Some(Control {
                kind: String::from("textarea"),
                value,
                placeholder: element.get_attr("placeholder").unwrap_or("").to_string(),
                checked: false,
                disabled: element.get_attr("disabled").is_some(),
                options: Vec::new(),
            });
            counters.retain(|(_, _, d)| *d <= depth);
            vars.truncate(vars_mark);
            return layout_box;
        }
        "button" => {
            layout_box.control = Some(Control {
                kind: String::from("button"),
                value: element.get_attr("value").unwrap_or("").to_string(),
                placeholder: String::new(),
                checked: false,
                disabled: element.get_attr("disabled").is_some(),
                options: Vec::new(),
            });
            // Children (the label) are laid out normally below.
        }
        _ => {}
    }

    // Sibling contexts for element children.
    let elem_children: Vec<&Element> = element
        .children
        .iter()
        .filter_map(|c| match c {
            Node::Element(e) => Some(e),
            _ => None,
        })
        .collect();
    let mut elem_index = 0usize;

    // Generated content: ::before is the first child box,
    // ::after the last. Replaced elements generate neither.
    let pseudo_ok = !matches!(
        element.tag.as_str(),
        "img" | "input" | "select" | "textarea" | "canvas" | "video"
            | "iframe" | "embed" | "object" | "br" | "hr" | "svg"
    ) && !element.tag.starts_with('#');
    if pseudo_ok {
        let decls = cascade.declarations_for_pseudo(
            ancestors, &ctx_elem, vars, "before");
        if let Some(pb) = pseudo_box(
            element, &layout_box.styles, &decls, counters, quote_depth, depth,
            dom_path, layout_box.is_link, ctx,
        ) {
            push_generated_child(&mut layout_box, pb);
        }
    }
    ancestors.push(ctx_elem);
    for (i, child) in element.children.iter().enumerate() {
        let child_path = if dom_path.is_empty() {
            alloc::format!("{}", i)
        } else {
            alloc::format!("{}/{}", dom_path, i)
        };
        match child {
            Node::Element(elem) => {
                let type_index =
                    elem_children[..elem_index].iter().filter(|s| s.tag == elem.tag).count();
                let type_count = elem_children.iter().filter(|s| s.tag == elem.tag).count();
                let child_ctx = ElemCtx {
                    element: elem,
                    index: elem_index,
                    sibling_count: elem_children.len(),
                    type_index,
                    type_count,
                    path: "",
                };
                let child_ctx_copy = child_ctx;
                elem_index += 1;
                // MathML script children render smaller.
                let mut child_inherited = layout_box.styles.clone();
                if matches!(element.tag.as_str(), "msup" | "msub" | "msubsup" | "mroot")
                    && elem_index > 1
                {
                    child_inherited.font_size *= 0.72;
                }
                let mut child_box = build_layout_tree(
                    elem,
                    &child_inherited,
                    &child_path,
                    cascade,
                    ancestors,
                    child_ctx,
                    vars,
                    counters,
                    quote_depth,
                    ctx,
                    layout_box.is_link,
                );
                if child_box.box_type == BoxType::None && elem.tag != "col" {
                    // <col> is display:none but carries the column
                    // width for table-layout:fixed; keep its box
                    // (render skips BoxType::None) for layout_table.
                    continue;
                }
                // <img> without a decoded image: alt-text child
                // only when alt text was actually specified (an
                // img with no src/alt is an empty replaced box).
                if elem.tag == "img" && elem.image.is_none() {
                    let alt = elem.get_attr("alt").unwrap_or("");
                    if !alt.is_empty() {
                        let mut text_box = LayoutBox::new(
                            "img",
                            BoxType::Inline,
                            child_box.styles.clone(),
                            &child_path,
                        );
                        text_box.text = Some(String::from(alt));
                        text_box.is_link = layout_box.is_link;
                        child_box.children.push(text_box);
                    }
                }
                // List markers: li, or display:list-item.
                if (elem.tag == "li" || child_box.styles.list_item)
                    && child_box.box_type != BoxType::None
                {
                    // Ordinal: ol start/reversed, li value.
                    let reversed = element.get_attr("reversed").is_some();
                    let li_count = element.children.iter()
                        .filter(|c| matches!(c, Node::Element(e) if e.tag == "li"))
                        .count() as i32;
                    let mut ordinal: i32 = element.get_attr("start")
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(if reversed && element.tag == "ol" {
                            li_count
                        } else {
                            1
                        });
                    let mut seen_item = false;
                    for sib in &element.children[..i] {
                        if let Node::Element(e) = sib {
                            if e.tag == "li" {
                                if let Some(v) = e.get_attr("value")
                                    .and_then(|v| v.trim().parse::<i32>().ok())
                                {
                                    ordinal = v;
                                }
                                ordinal += if reversed { -1 } else { 1 };
                                seen_item = true;
                            }
                        }
                    }
                    let _ = seen_item;
                    if let Some(v) = elem.get_attr("value")
                        .and_then(|v| v.trim().parse::<i32>().ok())
                    {
                        ordinal = v;
                    }
                    // Type: CSS list-style-type, else type attr,
                    // else UA default by parent.
                    let mut mtype = child_box.styles.list_style_type.clone();
                    if mtype.is_empty() {
                        let type_attr = elem.get_attr("type")
                            .or_else(|| element.get_attr("type"))
                            .unwrap_or("");
                        mtype = String::from(match type_attr {
                            "1" => "decimal",
                            "a" => "lower-alpha",
                            "A" => "upper-alpha",
                            "i" => "lower-roman",
                            "I" => "upper-roman",
                            "disc" | "circle" | "square" => type_attr,
                            _ => match element.tag.as_str() {
                                "ol" => "decimal",
                                _ => "disc",
                            },
                        });
                    }
                    // ::marker declarations (content/color).
                    let marker_decls = cascade.declarations_for_pseudo(
                        ancestors, &child_ctx_copy, vars, "marker");
                    let mut marker_styles =
                        LayoutStyles::inherited_from(&child_box.styles);
                    for (prop, val) in &marker_decls {
                        apply_declaration(
                            &mut marker_styles, prop, val,
                            &child_box.styles, ctx);
                    }
                    let marker_content = marker_styles.content.clone()
                        .filter(|c| {
                            let low = c.trim().to_ascii_lowercase();
                            low != "normal" && low != "none"
                        });
                    let marker = if child_box.styles.list_style_none
                        && marker_content.is_none()
                    {
                        None
                    } else if let Some(content) = &marker_content {
                        let mut qd = 0usize;
                        eval_content(
                            content, elem,
                            &[(
                                String::from("list-item"),
                                ordinal,
                                depth + 1,
                            )],
                            &marker_styles, &mut qd,
                        )
                        .map(|label| {
                            ListMarker::Text(label, marker_styles.color)
                        })
                    } else if mtype.starts_with('"') || mtype.starts_with('\'') {
                        Some(ListMarker::Text(
                            decode_css_string(
                                mtype.trim_matches(|c| c == '"' || c == '\''),
                            ),
                            marker_styles.color,
                        ))
                    } else if matches!(mtype.as_str(), "disc" | "circle" | "square") {
                        if marker_decls.is_empty() {
                            Some(ListMarker::Bullet)
                        } else {
                            Some(ListMarker::Text(
                                format_counter(ordinal, &mtype),
                                marker_styles.color,
                            ))
                        }
                    } else {
                        Some(ListMarker::Text(
                            alloc::format!(
                                "{}.",
                                format_counter(ordinal, &mtype)
                            ),
                            marker_styles.color,
                        ))
                    };
                    if let Some(m) = marker {
                        child_box.list_marker = Some(m);
                        if !child_box.styles.list_style_inside
                            && child_box.styles.padding[3] == "0"
                        {
                            child_box.styles.padding[3] =
                                String::from("18px");
                        }
                    }
                }
                // ::first-letter: style the first in-flow text
                // character (leading punctuation included),
                // skipping out-of-flow content.
                {
                    let fl_decls = cascade.declarations_for_pseudo(
                        ancestors, &child_ctx_copy, vars, "first-letter");
                    if !fl_decls.is_empty() {
                        apply_first_letter(
                            &mut child_box, &fl_decls, ctx);
                    }
                }
                // Flatten plain inline elements into the parent so
                // their text participates in line breaking (styles
                // already ride on the text boxes). Inline elements
                // with their own background/border/padding/margin
                // stay as atomic inline-block-ish boxes so the
                // decoration paints.
                let parent_is_flex_or_grid = matches!(
                    layout_box.box_type,
                    BoxType::Flex | BoxType::InlineFlex | BoxType::Grid | BoxType::InlineGrid
                );
                if child_box.box_type == BoxType::Inline
                    && elem.tag != "br"
                    && !va_atomic_needed(&child_box)
                    && !parent_is_flex_or_grid
                    && !is_math_tag(&element.tag)
                    && !is_math_tag(&elem.tag)
                    && !matches!(element.tag.as_str(), "table" | "thead" | "tbody" | "tfoot" | "tr" | "select")
                    && child_box.control.is_none()
                    && child_box.svg.is_none()
                    && !matches!(elem.tag.as_str(), "br" | "wbr")
                    && !has_box_decoration(&child_box.styles)
                    && child_box
                        .children
                        .iter()
                        .all(|c| c.is_inline_level() && !c.is_out_of_flow())
                {
                    for grand in child_box.children.drain(..) {
                        layout_box.children.push(grand);
                    }
                } else {
                    if child_box.box_type == BoxType::Inline
                        && has_box_decoration(&child_box.styles)
                        && !contains_block_or_float(&child_box)
                    {
                        child_box.box_type = BoxType::InlineBlock;
                        child_box.inline_decorated = true;
                    } else if child_box.box_type == BoxType::Inline
                        && va_atomic_needed(&child_box)
                        && !contains_block_level(&child_box)
                    {
                        child_box.box_type = BoxType::InlineBlock;
                    }
                    layout_box.children.push(child_box);
                }
            }
            Node::Text(text) => {
                if text.is_empty() {
                    continue;
                }
                let mut text_styles = layout_box.styles.clone();
                sanitize_text_styles(&mut text_styles);
                // vertical-align applies to the inline box, not
                // to anonymous text inside a block (or inside an
                // inline box that stays atomic as a group). Text
                // inside a flattened inline box carries the
                // alignment for that box.
                let parent_atomic_group = layout_box.box_type != BoxType::Inline
                    || ((layout_box.styles.vertical_align_len.is_some()
                        || !matches!(
                            layout_box.styles.vertical_align,
                            VerticalAlign::Baseline
                                | VerticalAlign::Sub
                                | VerticalAlign::Super
                        ))
                        && element
                            .children
                            .iter()
                            .any(|c| matches!(c, Node::Element(_))));
                if parent_atomic_group {
                    text_styles.vertical_align = VerticalAlign::Baseline;
                    text_styles.vertical_align_len = None;
                }
                let mut text_box =
                    LayoutBox::new(&element.tag, BoxType::Inline, text_styles, dom_path);
                text_box.text_va_own = layout_box.box_type == BoxType::Inline;
                text_box.text = Some(text.clone());
                text_box.is_link = layout_box.is_link;
                layout_box.children.push(text_box);
            }
            _ => {}
        }
    }
    ancestors.pop();
    if pseudo_ok {
        let decls = cascade.declarations_for_pseudo(
            ancestors, &ctx_elem, vars, "after");
        if let Some(pb) = pseudo_box(
            element, &layout_box.styles, &decls, counters, quote_depth, depth,
            dom_path, layout_box.is_link, ctx,
        ) {
            push_generated_child(&mut layout_box, pb);
        }
    }
    // Counter scope: a reset on a descendant also covers its
    // following siblings, so it dies only when this element
    // (its parent scope) finishes; this element's own reset
    // survives for its following siblings.
    counters.retain(|(_, _, d)| *d <= depth);
    vars.truncate(vars_mark);
    // A vertical-align:top/bottom inline box that stays atomic
    // (it has element children) aligns its whole aligned
    // subtree with the line box. When the subtree is only
    // same-size text atoms, the direct text is part of that
    // subtree at the same offset as a nested top/bottom
    // aligned span's text, so it must carry the alignment
    // into the group's inner line box instead of sitting on
    // the inner baseline half-leading below it
    // (vertical-align-nested-top-001: the two X glyphs were
    // 2px apart). Atomic children or different font sizes
    // keep baseline placement, where relative baselines
    // matter.
    if matches!(
        layout_box.styles.vertical_align,
        VerticalAlign::Top | VerticalAlign::Bottom
    ) && layout_box.styles.vertical_align_len.is_none()
        && layout_box.children.iter().all(|c| {
            c.box_type == BoxType::None
                || (c.text.is_some()
                    && (c.styles.font_size - layout_box.styles.font_size).abs() < 0.01
                    && matches!(
                        c.styles.vertical_align,
                        VerticalAlign::Baseline
                            | VerticalAlign::Top
                            | VerticalAlign::Bottom
                    ))
        })
    {
        let va = layout_box.styles.vertical_align;
        for c in &mut layout_box.children {
            if c.text.is_some()
                && c.styles.vertical_align == VerticalAlign::Baseline
            {
                c.styles.vertical_align = va;
            }
        }
    }
    layout_box
}

/// ::first-letter: split the first in-flow text atom so its
/// first letter (plus leading punctuation) carries the
/// pseudo-element styles.
fn apply_first_letter(
    b: &mut LayoutBox,
    decls: &[(String, String)],
    ctx: &Ctx,
) {
    fn find(b: &mut LayoutBox, decls: &[(String, String)], ctx: &Ctx) -> bool {
        for i in 0..b.children.len() {
            if b.children[i].box_type == BoxType::None
                || b.children[i].is_out_of_flow()
                || b.children[i].styles.float != Float::None
            {
                continue;
            }
            if b.children[i].text.is_some() {
                let text = b.children[i].text.clone().unwrap();
                let trimmed = text.trim_start();
                if trimmed.is_empty() {
                    continue;
                }
                // First letter plus preceding punctuation.
                let mut end = 0usize;
                let mut seen_letter = false;
                for (idx, ch) in trimmed.char_indices() {
                    end = idx + ch.len_utf8();
                    if ch.is_alphanumeric() {
                        seen_letter = true;
                        break;
                    }
                }
                if !seen_letter {
                    return false;
                }
                let lead_ws = text.len() - trimmed.len();
                let first = String::from(&text[..lead_ws + end]);
                let rest = String::from(&text[lead_ws + end..]);
                let mut first_box = b.children[i].clone_box_deep();
                first_box.text = Some(first);
                let originating = b.children[i].styles.clone();
                for (prop, val) in decls {
                    apply_declaration(
                        &mut first_box.styles, prop, val,
                        &originating, ctx);
                }
                sanitize_text_styles(&mut first_box.styles);
                // Re-apply font/colour after sanitising box model.
                for (prop, val) in decls {
                    apply_declaration(
                        &mut first_box.styles, prop, val,
                        &originating, ctx);
                }
                sanitize_text_styles(&mut first_box.styles);
                b.children[i].text = Some(rest);
                b.children.insert(i, first_box);
                return true;
            }
            if !b.children[i].is_inline_level() {
                return false;
            }
            if find(&mut b.children[i], decls, ctx) {
                return true;
            }
        }
        false
    }
    // The element's own text may be a direct child; also
    // handle a text-bearing box itself via children only.
    find(b, decls, ctx);
}

/// Insert a generated-content box with the same flattening /
/// decoration treatment as a plain inline element child.
fn push_generated_child(parent: &mut LayoutBox, mut child: LayoutBox) {
    let parent_is_flex_or_grid = matches!(
        parent.box_type,
        BoxType::Flex | BoxType::InlineFlex | BoxType::Grid | BoxType::InlineGrid
    );
    if child.box_type == BoxType::Inline
        && !va_atomic_needed(&child)
        && !parent_is_flex_or_grid
        && !matches!(parent.tag.as_str(), "table" | "thead" | "tbody" | "tfoot" | "tr" | "select")
        && !has_box_decoration(&child.styles)
        && child.children.iter().all(|c| c.is_inline_level() && !c.is_out_of_flow())
        && !child.is_out_of_flow()
        && child.styles.float == Float::None
    {
        for grand in child.children.drain(..) {
            parent.children.push(grand);
        }
    } else {
        if child.box_type == BoxType::Inline
            && has_box_decoration(&child.styles)
            && !contains_block_or_float(&child)
        {
            child.box_type = BoxType::InlineBlock;
            child.inline_decorated = true;
        } else if child.box_type == BoxType::Inline
            && va_atomic_needed(&child)
            && !contains_block_level(&child)
        {
            child.box_type = BoxType::InlineBlock;
        }
        parent.children.push(child);
    }
}

/// counter-reset / -increment / -set from one box's styles.
/// Counters are (name, value, scope depth); see the retain in
/// build_layout_tree for scoping.
fn apply_counters(
    styles: &LayoutStyles,
    counters: &mut Vec<(String, i32, usize)>,
    depth: usize,
) {
    fn pairs(raw: &str, default: i32) -> Vec<(String, i32)> {
        let toks: Vec<&str> = raw.split_whitespace().collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i < toks.len() {
            let name = toks[i];
            if name == "none" {
                return Vec::new();
            }
            let mut value = default;
            if i + 1 < toks.len() {
                if let Ok(v) = toks[i + 1].parse::<i32>() {
                    value = v;
                    i += 1;
                }
            }
            out.push((String::from(name), value));
            i += 1;
        }
        out
    }
    if let Some(raw) = &styles.counter_reset {
        for (name, value) in pairs(raw, 0) {
            counters.push((name, value, depth));
        }
    }
    if let Some(raw) = &styles.counter_increment {
        for (name, delta) in pairs(raw, 1) {
            match counters.iter_mut().rev().find(|(n, _, _)| *n == name) {
                Some(slot) => slot.1 += delta,
                None => counters.push((name, delta, depth)),
            }
        }
    }
    if let Some(raw) = &styles.counter_set {
        for (name, value) in pairs(raw, 0) {
            match counters.iter_mut().rev().find(|(n, _, _)| *n == name) {
                Some(slot) => slot.1 = value,
                None => counters.push((name, value, depth)),
            }
        }
    }
}

fn format_counter(value: i32, style: &str) -> String {
    match style {
        "none" => String::new(),
        "decimal-leading-zero" => {
            if (0..10).contains(&value) {
                alloc::format!("0{}", value)
            } else {
                alloc::format!("{}", value)
            }
        }
        "lower-alpha" | "upper-alpha" | "lower-latin" | "upper-latin" => {
            if value <= 0 {
                return alloc::format!("{}", value);
            }
            let mut n = value;
            let mut out = String::new();
            while n > 0 {
                n -= 1;
                let c = (b'a' + (n % 26) as u8) as char;
                out.insert(0, c);
                n /= 26;
            }
            if style.starts_with("upper") {
                out.to_ascii_uppercase()
            } else {
                out
            }
        }
        "lower-roman" | "upper-roman" => {
            if !(1..4000).contains(&value) {
                return alloc::format!("{}", value);
            }
            let table = [
                (1000, "m"), (900, "cm"), (500, "d"), (400, "cd"),
                (100, "c"), (90, "xc"), (50, "l"), (40, "xl"),
                (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i"),
            ];
            let mut n = value;
            let mut out = String::new();
            for (v, sym) in table {
                while n >= v {
                    out.push_str(sym);
                    n -= v;
                }
            }
            if style.starts_with("upper") {
                out.to_ascii_uppercase()
            } else {
                out
            }
        }
        "disc" => String::from("\u{2022}"),
        "circle" => String::from("\u{25e6}"),
        "square" => String::from("\u{25aa}"),
        "disclosure-open" => String::from("\u{25be}"),
        "disclosure-closed" => String::from("\u{25b8}"),
        "lower-greek" | "upper-greek" => {
            if value <= 0 {
                return alloc::format!("{}", value);
            }
            let letters: Vec<char> =
                "αβγδεζηθικλμνξοπρστυφχψω".chars().collect();
            let mut n = value;
            let mut out = String::new();
            while n > 0 {
                n -= 1;
                out.insert(0, letters[(n % 24) as usize]);
                n /= 24;
            }
            if style.starts_with("upper") {
                out.to_uppercase()
            } else {
                out
            }
        }
        "cjk-decimal" => {
            let digits = ['\u{3007}', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
            let mut out = String::new();
            if value < 0 {
                out.push('-');
            }
            for ch in alloc::format!("{}", value.abs()).chars() {
                out.push(digits[ch as usize - '0' as usize]);
            }
            out
        }
        "hiragana" | "hiragana-iroha" | "katakana" | "katakana-iroha" => {
            if value <= 0 {
                return alloc::format!("{}", value);
            }
            let letters: Vec<char> = match style {
                "hiragana" => "あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほまみむめもやゆよらりるれろわをん".chars().collect(),
                "katakana" => "アイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワヲン".chars().collect(),
                "hiragana-iroha" => "いろはにほへとちりぬるをわかよたれそつねならむうゐのおくやまけふこえてあさきゆめみしゑひもせす".chars().collect(),
                _ => "イロハニホヘトチリヌルヲワカヨタレソツネナラムウヰノオクヤマケフコエテアサキユメモシヱヒモセス".chars().collect(),
            };
            let base = letters.len() as i32;
            let mut n = value;
            let mut out = String::new();
            while n > 0 {
                n -= 1;
                out.insert(0, letters[(n % base) as usize]);
                n /= base;
            }
            out
        }
        _ if style.starts_with("symbols(") => {
            // symbols(<system> "a" "b" ...) — cyclic/fixed/
            // alphabetic/numeric/symbolic approximated.
            let inner = style.trim_start_matches("symbols(")
                .trim_end_matches(')');
            let mut syms: Vec<String> = Vec::new();
            let bytes = inner.as_bytes();
            let mut i = 0usize;
            while i < bytes.len() {
                if bytes[i] == b'"' || bytes[i] == b'\'' {
                    let q = bytes[i];
                    i += 1;
                    let start = i;
                    while i < bytes.len() && bytes[i] != q {
                        if bytes[i] == b'\\' { i += 1; }
                        i += 1;
                    }
                    syms.push(decode_css_string(&inner[start..i.min(inner.len())]));
                }
                i += 1;
            }
            if syms.is_empty() || value <= 0 {
                return alloc::format!("{}", value);
            }
            let system = inner.split_whitespace().next().unwrap_or("symbolic");
            match system {
                "fixed" => syms.get((value - 1) as usize)
                    .cloned()
                    .unwrap_or_else(|| alloc::format!("{}", value)),
                "alphabetic" => {
                    let base = syms.len() as i32;
                    let mut n = value;
                    let mut out = String::new();
                    while n > 0 {
                        n -= 1;
                        out.insert_str(0, &syms[(n % base) as usize]);
                        n /= base;
                    }
                    out
                }
                "numeric" => {
                    let base = syms.len() as i32;
                    if base < 2 {
                        return alloc::format!("{}", value);
                    }
                    let mut n = value;
                    let mut out = String::new();
                    if n == 0 {
                        return syms[0].clone();
                    }
                    while n > 0 {
                        out.insert_str(0, &syms[(n % base) as usize]);
                        n /= base;
                    }
                    out
                }
                "symbolic" => {
                    let idx = ((value - 1) as usize) % syms.len();
                    let reps = ((value - 1) as usize) / syms.len() + 1;
                    syms[idx].repeat(reps)
                }
                _ => syms[((value - 1) as usize) % syms.len()].clone(),
            }
        }
        _ => alloc::format!("{}", value),
    }
}

/// Decode a CSS string literal body (escapes already stripped
/// of quotes by the caller).
fn decode_css_string(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            None => {}
            Some('\n') | Some('\r') => {
                chars.next();
            }
            Some(h) if h.is_ascii_hexdigit() => {
                let mut hex = String::new();
                while hex.len() < 6 {
                    match chars.peek() {
                        Some(h) if h.is_ascii_hexdigit() => {
                            hex.push(*h);
                            chars.next();
                        }
                        _ => break,
                    }
                }
                if matches!(chars.peek(), Some(' ') | Some('\t')) {
                    chars.next();
                }
                let cp = u32::from_str_radix(&hex, 16).unwrap_or(0xfffd);
                out.push(char::from_u32(cp).filter(|c| *c != '\0').unwrap_or('\u{fffd}'));
            }
            Some(other) => {
                out.push(*other);
                chars.next();
            }
        }
    }
    out
}

fn quote_pair(styles: &LayoutStyles, depth: usize) -> (String, String) {
    if styles.quotes.is_empty() {
        // quotes: auto — language default pairs.
        if depth == 0 {
            (String::from("\u{201c}"), String::from("\u{201d}"))
        } else {
            (String::from("\u{2018}"), String::from("\u{2019}"))
        }
    } else {
        styles.quotes[depth.min(styles.quotes.len() - 1)].clone()
    }
}

/// Split a function argument list on top-level commas
/// (quotes and nested parens protected).
fn split_fn_args(a: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote = 0u8;
    let mut depth = 0i32;
    for ch in a.chars() {
        if quote != 0 {
            cur.push(ch);
            if ch as u32 == quote as u32 {
                quote = 0;
            }
        } else if ch == '"' || ch == '\'' {
            quote = ch as u8;
            cur.push(ch);
        } else if ch == '(' {
            depth += 1;
            cur.push(ch);
        } else if ch == ')' {
            depth -= 1;
            cur.push(ch);
        } else if ch == ',' && depth == 0 {
            parts.push(core::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    parts.push(cur);
    parts
}

/// Evaluate a `content` value to text. None = no box
/// (none/normal). url()/image components contribute no text
/// but still generate the box (sized by its own styles).
fn eval_content(
    raw: &str,
    element: &Element,
    counters: &[(String, i32, usize)],
    styles: &LayoutStyles,
    quote_depth: &mut usize,
) -> Option<String> {
    let v = raw.trim();
    let low = v.to_ascii_lowercase();
    if low == "none" || low == "normal" {
        return None;
    }
    let bytes = v.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '/' {
            break; // alternative text after the slash
        }
        if c == '"' || c == '\'' {
            let quote = bytes[i];
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != quote {
                if bytes[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            out.push_str(&decode_css_string(&v[start..i.min(v.len())]));
            i = (i + 1).min(bytes.len());
            continue;
        }
        // Identifier or function.
        let start = i;
        while i < bytes.len()
            && ((bytes[i] as char).is_ascii_alphanumeric()
                || bytes[i] == b'-' || bytes[i] == b'_')
        {
            i += 1;
        }
        if start == i {
            i += 1;
            continue;
        }
        let name = v[start..i].to_ascii_lowercase();
        let mut arg: Option<String> = None;
        if i < bytes.len() && bytes[i] == b'(' {
            let mut depth = 0i32;
            let astart = i + 1;
            let mut j = i;
            let mut quote = 0u8;
            while j < bytes.len() {
                let b = bytes[j];
                if quote != 0 {
                    if b == quote {
                        quote = 0;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = b;
                } else if b == b'(' {
                    depth += 1;
                } else if b == b')' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                j += 1;
            }
            arg = Some(String::from(&v[astart..j.min(v.len())]));
            i = (j + 1).min(bytes.len());
        }
        match name.as_str() {
            "attr" => {
                if let Some(a) = &arg {
                    let attr_name = a.split(',').next().unwrap_or("").trim();
                    let fallback = a.split_once(',').map(|(_, f)| {
                        decode_css_string(
                            f.trim().trim_matches(|c| c == '"' || c == '\''),
                        )
                    });
                    // HTML attribute names are ASCII
                    // case-insensitive in attr().
                    let found = element.get_attr(attr_name)
                        .or_else(|| element.attributes.iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case(attr_name))
                            .map(|(_, v)| v.as_str()));
                    match found {
                        Some(val) => out.push_str(val),
                        None => {
                            if let Some(f) = fallback {
                                out.push_str(&f);
                            }
                        }
                    }
                }
            }
            "counter" => {
                if let Some(a) = &arg {
                    let parts = split_fn_args(a);
                    let cname = parts.first().map(|s| s.trim()).unwrap_or("");
                    let style_owned = parts.get(1).map(|s| String::from(s.trim()));
                    let style = style_owned.as_deref().unwrap_or("decimal");
                    let value = counters.iter().rev()
                        .find(|(n, _, _)| n == cname)
                        .map(|(_, v, _)| *v)
                        .unwrap_or(0);
                    out.push_str(&format_counter(value, style));
                }
            }
            "counters" => {
                if let Some(a) = &arg {
                    // counters(name, "sep"[, style])
                    let parts = split_fn_args(a);
                    let cname = parts.first().map(|s| s.trim()).unwrap_or("");
                    let sep = parts.get(1).map(|s| {
                        decode_css_string(
                            s.trim().trim_matches(|c| c == '"' || c == '\''),
                        )
                    }).unwrap_or_default();
                    let style = parts.get(2).map(|s| s.trim()).unwrap_or("decimal");
                    let values: Vec<String> = counters.iter()
                        .filter(|(n, _, _)| n == cname)
                        .map(|(_, v, _)| format_counter(*v, style))
                        .collect();
                    if values.is_empty() {
                        out.push_str(&format_counter(0, style));
                    } else {
                        out.push_str(&values.join(&sep));
                    }
                }
            }
            "open-quote" | "no-open-quote" => {
                if name == "open-quote" && !styles.quotes_none {
                    out.push_str(&quote_pair(styles, *quote_depth).0);
                }
                *quote_depth += 1;
            }
            "close-quote" | "no-close-quote" => {
                if *quote_depth > 0 {
                    *quote_depth -= 1;
                    if name == "close-quote" && !styles.quotes_none {
                        out.push_str(&quote_pair(styles, *quote_depth).1);
                    }
                }
            }
            _ => {} // url()/image-set()/etc: box, no text
        }
    }
    Some(out)
}

/// Build a ::before/::after box, if its `content` generates one.
#[allow(clippy::too_many_arguments)]
fn pseudo_box(
    element: &Element,
    originating: &LayoutStyles,
    decls: &[(String, String)],
    counters: &mut Vec<(String, i32, usize)>,
    quote_depth: &mut usize,
    depth: usize,
    dom_path: &str,
    in_link: bool,
    ctx: &Ctx,
) -> Option<LayoutBox> {
    if decls.is_empty() {
        return None;
    }
    let mut styles = LayoutStyles::inherited_from(originating);
    styles.display = BoxType::Inline;
    for (prop, val) in decls {
        if prop == "writing-mode" || prop == "direction" {
            apply_declaration(&mut styles, prop, val, originating, ctx);
        }
    }
    for (prop, val) in decls {
        apply_declaration(&mut styles, prop, val, originating, ctx);
    }
    rewrite_ahem_ch(&mut styles);
    if styles.display == BoxType::None {
        return None;
    }
    let content = styles.content.clone()?;
    // Counter operations on the pseudo apply before its
    // content is evaluated; a display:none pseudo (above)
    // generates no box and does not touch counters.
    let text = {
        // Evaluate after counter ops, but none/normal must not
        // touch counters either: check first.
        let low = content.trim().to_ascii_lowercase();
        if low == "none" || low == "normal" {
            return None;
        }
        apply_counters(&styles, counters, depth + 1);
        eval_content(&content, element, counters, &styles, quote_depth)?
    };
    if matches!(styles.position, Position::Absolute | Position::Fixed)
        && matches!(styles.display, BoxType::Inline | BoxType::InlineBlock)
    {
        styles.was_inline = true;
        styles.display = BoxType::Block;
    }
    if styles.float != Float::None && styles.display == BoxType::Inline {
        styles.display = BoxType::Block;
    }
    let box_type = styles.display;
    let mut b = LayoutBox::new("::before", box_type, styles, dom_path);
    b.is_link = in_link;
    if !text.is_empty() {
        let mut text_styles = b.styles.clone();
        sanitize_text_styles(&mut text_styles);
        let mut text_box = LayoutBox::new("::before", BoxType::Inline, text_styles, dom_path);
        text_box.text = Some(text);
        text_box.is_link = in_link;
        b.children.push(text_box);
    }
    // content: url(data:...) — replaced generated image.
    if b.image.is_none() {
        b.image = content_image(&b.styles);
    }
    Some(b)
}


/// Does this inline box contain a block-level in-flow child
/// (possibly through nested inline boxes)? Such boxes split
/// around the block (CSS 2.1 anonymous block boxes).
/// Like contains_block_level, but a float also breaks the
/// inline box: the float's containing block is the nearest
/// block ancestor, so inline padding/border/margin around it
/// must not offset it.
fn contains_block_or_float(b: &LayoutBox) -> bool {
    b.children.iter().any(|c| {
        if c.box_type == BoxType::None || c.is_out_of_flow() {
            false
        } else if c.styles.float != Float::None {
            true
        } else if !c.is_inline_level() {
            true
        } else {
            c.box_type == BoxType::Inline && c.text.is_none()
                && contains_block_or_float(c)
        }
    })
}

fn contains_block_level(b: &LayoutBox) -> bool {
    b.children.iter().any(|c| {
        if c.box_type == BoxType::None || c.is_out_of_flow() {
            false
        } else if !c.is_inline_level() {
            true
        } else {
            c.box_type == BoxType::Inline && c.text.is_none() && contains_block_level(c)
        }
    })
}

enum SplitPiece {
    /// Inline fragment: template box (styles/tag/path) + children.
    Frag(LayoutBox, Vec<LayoutBox>),
    Block(LayoutBox),
}

fn split_inline_into(
    span: LayoutBox,
    pieces: &mut Vec<SplitPiece>,
    current: &mut Vec<LayoutBox>,
) {
    let mut template = LayoutBox::new(
        &span.tag,
        BoxType::Inline,
        span.styles.clone(),
        span.dom_path.as_deref().unwrap_or(""),
    );
    template.attrs = span.attrs.clone();
    template.is_link = span.is_link;
    for child in span.children {
        let block_level = child.box_type != BoxType::None
            && !child.is_out_of_flow()
            && (child.styles.float != Float::None
                || !child.is_inline_level());
        if block_level {
            pieces.push(SplitPiece::Frag(
                template.clone_box_shallow(),
                core::mem::take(current),
            ));
            let mut child = child;
            // Group effects of the inline box still apply to
            // the block piece: opacity multiplies, a relative
            // offset/z-index carries over to a static block.
            child.styles.opacity *= template.styles.opacity;
            if template.styles.position == Position::Relative
                && child.styles.position == Position::Static
            {
                child.styles.position = Position::Relative;
                child.styles.top = template.styles.top.clone();
                child.styles.left = template.styles.left.clone();
                child.styles.right = template.styles.right.clone();
                child.styles.bottom = template.styles.bottom.clone();
                child.styles.z_index = template.styles.z_index;
                child.styles.z_auto = template.styles.z_auto;
                if child.styles.float != Float::None {
                    // The relpos inline is the containing block
                    // for abspos descendants of the float; its
                    // inline padding is part of that padding
                    // box, so it rides on the float piece.
                    for side in [1usize, 3] {
                        let tpl = template.styles.padding[side].clone();
                        if !raw_len_is_zero(&tpl) {
                            let own = child.styles.padding[side].clone();
                            child.styles.padding[side] = if raw_len_is_zero(&own) {
                                tpl
                            } else {
                                alloc::format!("calc({} + {})", own, tpl)
                            };
                        }
                    }
                }
            }
            split_block_in_inline(&mut child);
            pieces.push(SplitPiece::Block(child));
        } else if child.box_type == BoxType::Inline
            && child.text.is_none()
            && child.styles.float == Float::None
            && !child.is_out_of_flow()
            && contains_block_or_float(&child)
        {
            // Nested split: its fragments join the current
            // segment, its blocks break it. Flush this span's
            // segment around nested blocks by recursing with a
            // marker: simpler to collect nested pieces first.
            let mut nested: Vec<SplitPiece> = Vec::new();
            let mut nested_current: Vec<LayoutBox> = Vec::new();
            split_inline_into(child, &mut nested, &mut nested_current);
            for piece in nested {
                match piece {
                    SplitPiece::Frag(t, kids) => {
                        // Wrap nested fragment as a box in the
                        // current segment if decorated, else
                        // splice its children.
                        if has_box_decoration(&t.styles) {
                            let mut frag = t;
                            frag.box_type = BoxType::InlineBlock;
                            frag.inline_decorated = true;
                            frag.children = kids;
                            current.push(frag);
                        } else {
                            current.extend(kids);
                        }
                    }
                    SplitPiece::Block(mut b) => {
                        b.styles.opacity *= template.styles.opacity;
                        if template.styles.position == Position::Relative
                            && b.styles.position == Position::Static
                        {
                            b.styles.position = Position::Relative;
                            b.styles.top = template.styles.top.clone();
                            b.styles.left = template.styles.left.clone();
                            b.styles.right = template.styles.right.clone();
                            b.styles.bottom = template.styles.bottom.clone();
                            b.styles.z_index = template.styles.z_index;
                            b.styles.z_auto = template.styles.z_auto;
                        }
                        pieces.push(SplitPiece::Frag(
                            template.clone_box_shallow(),
                            core::mem::take(current),
                        ));
                        pieces.push(SplitPiece::Block(b));
                    }
                }
            }
        } else {
            let mut child = child;
            split_block_in_inline(&mut child);
            current.push(child);
        }
    }
    pieces.push(SplitPiece::Frag(template, core::mem::take(current)));
}

fn is_table_box(b: &LayoutBox) -> bool {
    matches!(b.box_type, BoxType::Table | BoxType::InlineTable)
}
fn is_table_cell(b: &LayoutBox) -> bool {
    b.styles.table_cell && b.box_type != BoxType::None
}
fn is_table_row(b: &LayoutBox) -> bool {
    b.styles.table_row && b.box_type != BoxType::None
}
fn is_table_caption(b: &LayoutBox) -> bool {
    b.styles.table_caption && b.box_type != BoxType::None
}
fn is_table_section(b: &LayoutBox) -> bool {
    b.styles.table_section && b.box_type != BoxType::None
}

fn anonymous_box(parent: &LayoutBox, tag: &str, box_type: BoxType) -> LayoutBox {
    let mut styles = parent.styles.clone();
    styles.display = box_type;
    styles.margin = core::array::from_fn(|_| String::from("0"));
    styles.padding = core::array::from_fn(|_| String::from("0"));
    styles.border_width = core::array::from_fn(|_| String::from("0"));
    styles.border_color = [None; 4];
    styles.background_color = None;
    styles.background_layers = Vec::new();
    styles.width = None;
    styles.height = None;
    styles.min_width = None;
    styles.max_width = None;
    styles.min_height = None;
    styles.max_height = None;
    styles.float = Float::None;
    styles.clear = String::new();
    styles.position = Position::Static;
    styles.flow_root = false;
    if tag == "table" {
        styles.border_spacing = 0.0;
    }
    styles.table_cell = tag == "td";
    if tag == "td" {
        // Anonymous cell: vertical-align initial (baseline),
        // not the td UA middle.
        styles.vertical_align = VerticalAlign::Baseline;
        styles.vertical_align_len = None;
    }
    styles.table_row = tag == "tr";
    styles.table_caption = false;
    styles.table_section = false;
    styles.opacity = 1.0;
    LayoutBox::new(tag, box_type, styles, parent.dom_path.as_deref().unwrap_or(""))
}

/// Anonymous table box generation (CSS2 17.2.1): cells outside
/// a row get an anonymous row (and table), rows outside a table
/// get an anonymous table, and non-cell content of a table/row
/// gets an anonymous cell.
fn fixup_table_boxes(b: &mut LayoutBox) {
    // A colgroup can only contain col elements: anything else
    // the parser nested inside it (a stray td/tr after an
    // unclosed colgroup) belongs to the table, after the group.
    if is_table_box(b) {
        let mut i = 0usize;
        while i < b.children.len() {
            if b.children[i].tag == "colgroup"
                && b.children[i].children.iter().any(|c| c.tag != "col")
            {
                let group = &mut b.children[i];
                let kids = core::mem::take(&mut group.children);
                let (cols, mut rest): (Vec<LayoutBox>, Vec<LayoutBox>) =
                    kids.into_iter().partition(|c| c.tag == "col");
                b.children[i].children = cols;
                for (j, kid) in rest.drain(..).enumerate() {
                    b.children.insert(i + 1 + j, kid);
                }
            }
            i += 1;
        }
    }
    if is_table_box(b)
        && (matches!(b.styles.overflow_x, Overflow::Hidden | Overflow::Clip)
            || matches!(b.styles.overflow_y, Overflow::Hidden | Overflow::Clip))
    {
        fn mark(b: &mut LayoutBox) {
            if b.styles.table_cell {
                b.styles.table_cell_bfc = true;
            }
            for c in &mut b.children {
                mark(c);
            }
        }
        mark(b);
    }
    for child in &mut b.children {
        fixup_table_boxes(child);
    }
    if matches!(b.box_type, BoxType::Flex | BoxType::InlineFlex
        | BoxType::Grid | BoxType::InlineGrid)
        || b.text.is_some()
    {
        return;
    }
    #[derive(PartialEq, Clone, Copy)]
    enum Kind { Keep, Cell, Row, Other, Space }
    let kind_of = |c: &LayoutBox, parent: &LayoutBox| -> Kind {
        if c.box_type == BoxType::None || c.is_out_of_flow() {
            return Kind::Keep;
        }
        if is_whitespace_text(c) {
            return Kind::Space;
        }
        if matches!(parent.box_type, BoxType::Table | BoxType::InlineTable) {
            if is_table_caption(c) || is_table_section(c) || is_table_row(c)
                || matches!(c.tag.as_str(), "col" | "colgroup")
            {
                Kind::Keep
            } else if is_table_cell(c) {
                Kind::Cell
            } else {
                Kind::Other
            }
        } else if is_table_row(parent) {
            if is_table_cell(c) { Kind::Keep } else { Kind::Other }
        } else if is_table_section(parent) {
            if is_table_row(c) {
                Kind::Keep
            } else if is_table_cell(c) {
                Kind::Cell
            } else {
                Kind::Other
            }
        } else if is_table_row(c) || is_table_caption(c) || is_table_section(c) {
            Kind::Row
        } else if is_table_cell(c) {
            Kind::Cell
        } else {
            Kind::Keep
        }
    };
    let children = core::mem::take(&mut b.children);
    let mut out: Vec<LayoutBox> = Vec::new();
    let mut run: Vec<LayoutBox> = Vec::new();
    let mut run_kind = Kind::Keep;
    // An anonymous table wrapper around a stray row/cell is
    // inline-level when it sits in inline content (the cell
    // was in an inline formatting context, so following text
    // flows beside it, not below it); block-level otherwise.
    let anon_table_type = if b.is_inline_level()
        || children.iter().any(|c| {
            c.box_type != BoxType::None
                && !c.is_out_of_flow()
                && c.styles.float == Float::None
                && !is_table_cell(c)
                && !is_table_row(c)
                && !is_table_caption(c)
                && c.is_inline_level()
                && !is_whitespace_text(c)
        })
    {
        BoxType::InlineTable
    } else {
        BoxType::Table
    };
    // Flush a run of Cell/Row/Other children into anonymous boxes.
    macro_rules! flush {
        () => {
            if !run.is_empty() {
                let kids = core::mem::take(&mut run);
                match (is_table_box(b)
                    || is_table_section(b), run_kind)
                {
                    _ if is_table_row(b) => {
                        let mut cell = anonymous_box(b, "td", BoxType::Block);
                        cell.children = kids;
                        out.push(cell);
                    }
                    (true, Kind::Cell) => {
                        let mut row = anonymous_box(b, "tr", BoxType::Block);
                        row.children = kids;
                        out.push(row);
                    }
                    (true, _) => {
                        let mut cell = anonymous_box(b, "td", BoxType::Block);
                        cell.children = kids;
                        let mut row = anonymous_box(b, "tr", BoxType::Block);
                        row.children = vec![cell];
                        out.push(row);
                    }
                    (false, Kind::Row) => {
                        let mut table = anonymous_box(b, "table", anon_table_type);
                        table.children = kids;
                        out.push(table);
                    }
                    (false, Kind::Cell) => {
                        let mut row = anonymous_box(b, "tr", BoxType::Block);
                        row.children = kids;
                        let mut table = anonymous_box(b, "table", anon_table_type);
                        table.children = vec![row];
                        out.push(table);
                    }
                    _ => out.extend(kids),
                }
            }
        };
    }
    for child in children {
        let kind = kind_of(&child, b);
        match kind {
            Kind::Keep => {
                flush!();
                out.push(child);
            }
            Kind::Space => {
                // Whitespace between table parts is dropped;
                // elsewhere it is normal inline content. Inside
                // an Other run it belongs to the anonymous cell.
                if run_kind == Kind::Other && !run.is_empty() {
                    run.push(child);
                } else if is_table_box(b)
                    || is_table_row(b) || is_table_section(b)
                {
                    // dropped
                } else {
                    flush!();
                    out.push(child);
                }
            }
            Kind::Other if is_table_row(b) => {
                if run_kind != Kind::Other {
                    flush!();
                    run_kind = Kind::Other;
                }
                run.push(child);
            }
            k => {
                if run_kind != k {
                    flush!();
                    run_kind = k;
                }
                run.push(child);
            }
        }
    }
    flush!();
    b.children = out;
}

/// Split inline boxes containing block-level children into
/// inline fragments around anonymous blocks, in every block
/// container. Margins of the block then collapse with
/// neighbouring blocks through empty fragments naturally.
fn split_block_in_inline(b: &mut LayoutBox) {
    if matches!(b.box_type, BoxType::Block | BoxType::InlineBlock) && b.text.is_none() {
        let children = core::mem::take(&mut b.children);
        let mut out: Vec<LayoutBox> = Vec::new();
        for child in children {
            if child.box_type == BoxType::Inline
                && child.text.is_none()
                && child.styles.float == Float::None
                && !child.is_out_of_flow()
                && contains_block_or_float(&child)
            {
                let nowrap = matches!(
                    child.styles.white_space,
                    WhiteSpace::Nowrap | WhiteSpace::Pre
                );
                let mut pieces: Vec<SplitPiece> = Vec::new();
                let mut current: Vec<LayoutBox> = Vec::new();
                split_inline_into(child, &mut pieces, &mut current);
                if nowrap {
                    // A float inside a nowrap inline box does
                    // not create a soft-break opportunity in
                    // the nowrap segment: line breaking must
                    // see the segment whole (it wraps to the
                    // next line as a unit), with the float
                    // anchored in the line the segment lands
                    // on. Move the float piece after the
                    // following fragment so the segment is one
                    // inline run; float placement then anchors
                    // it at that run's last line.
                    let block_positions: Vec<usize> = pieces.iter()
                        .enumerate()
                        .filter(|(_, p)| matches!(p, SplitPiece::Block(_)))
                        .map(|(idx, _)| idx)
                        .collect();
                    if block_positions.len() == 1 {
                        let bp = block_positions[0];
                        let is_float = match &pieces[bp] {
                            SplitPiece::Block(bx) => {
                                bx.styles.float != Float::None
                            }
                            _ => false,
                        };
                        // Only when the nowrap segment has
                        // content on both sides of the float:
                        // a float at the segment start anchors
                        // in the preceding line context as
                        // usual (float-nowrap-4).
                        let content_before = pieces[..bp].iter().any(|p| match p {
                            SplitPiece::Frag(_, kids) => {
                                kids.iter().any(|k| !is_whitespace_text(k))
                            }
                            SplitPiece::Block(_) => false,
                        });
                        let content_after = pieces[bp + 1..].iter().any(|p| match p {
                            SplitPiece::Frag(_, kids) => {
                                kids.iter().any(|k| !is_whitespace_text(k))
                            }
                            SplitPiece::Block(_) => false,
                        });
                        if is_float && content_before && content_after {
                            let piece = pieces.remove(bp);
                            pieces.push(piece);
                        }
                    }
                }
                let frag_count = pieces
                    .iter()
                    .filter(|p| matches!(p, SplitPiece::Frag(..)))
                    .count();
                // Does any fragment carry real inline content,
                // and did the split inline box have margin/
                // border/padding on both inline sides?
                let any_frag_content = pieces.iter().any(|p| match p {
                    SplitPiece::Frag(_, kids) => {
                        kids.iter().any(|k| !is_whitespace_text(k))
                    }
                    SplitPiece::Block(_) => false,
                });
                let both_inline_sides_decorated = pieces.iter().any(|p| match p {
                    SplitPiece::Frag(t, _) => [1usize, 3].iter().all(|&side| {
                        !raw_len_is_zero(&t.styles.margin[side])
                            || !raw_len_is_zero(&t.styles.padding[side])
                            || !border_side_is_zero(&t.styles, side)
                    }),
                    SplitPiece::Block(_) => false,
                });
                let mut frag_idx = 0usize;
                for piece in pieces {
                    match piece {
                        SplitPiece::Block(bx) => out.push(bx),
                        SplitPiece::Frag(template, mut kids) => {
                            let first = frag_idx == 0;
                            let last = frag_idx + 1 == frag_count;
                            frag_idx += 1;
                            // Whitespace at fragment edges is
                            // collapsed away.
                            while kids.first().map(|k| is_whitespace_text(k)).unwrap_or(false) {
                                kids.remove(0);
                            }
                            while kids.last().map(|k| is_whitespace_text(k)).unwrap_or(false) {
                                kids.pop();
                            }
                            if !has_box_decoration(&template.styles) {
                                out.extend(kids);
                            } else if kids.is_empty()
                                && template.styles.background_color.is_none()
                                && template.styles.background_layers.iter().all(|l| !l.has_image())
                                && template.styles.padding.iter().all(|p| raw_len_is_zero(p))
                                && (0..4).all(|i| border_side_is_zero(&template.styles, i))
                                && raw_len_is_zero(&template.styles.margin[1])
                                && raw_len_is_zero(&template.styles.margin[3])
                            {
                                // Empty undecorated fragment: no
                                // line box, margins collapse through.
                            } else {
                                let mut frag = template;
                                frag.box_type = BoxType::InlineBlock;
                                frag.inline_decorated = true;
                                frag.children = kids;
                                // Inline width/height do not apply.
                                // Vertical margins are kept, matching
                                // how a plain decorated inline box
                                // is laid out in this engine (the
                                // split/unsplit pair must agree).
                                frag.styles.width = None;
                                frag.styles.height = None;
                                // Inline-start extras belong to
                                // the first fragment, inline-end
                                // to the last (sides swap in RTL).
                                let (start_side, end_side) =
                                    if frag.styles.direction_rtl {
                                        (1usize, 3usize)
                                    } else {
                                        (3usize, 1usize)
                                    };
                                if !first {
                                    frag.styles.margin[start_side] = String::from("0");
                                    frag.styles.padding[start_side] = String::from("0");
                                    frag.styles.border_width[start_side] = String::from("0");
                                }
                                if !last {
                                    frag.styles.margin[end_side] = String::from("0");
                                    frag.styles.padding[end_side] = String::from("0");
                                    frag.styles.border_width[end_side] = String::from("0");
                                }
                                // An empty fragment with no inline
                                // margin/border/padding left (after
                                // start/end stripping) generates no
                                // line box: its top/bottom borders
                                // have zero width to paint on, and
                                // block margins collapse through it.
                                let empty_no_inline_extras = frag.children.is_empty()
                                    && [1usize, 3].iter().all(|&side| {
                                        raw_len_is_zero(&frag.styles.margin[side])
                                            && raw_len_is_zero(&frag.styles.padding[side])
                                            && border_side_is_zero(&frag.styles, side)
                                    })
                                    // Whitespace-only fragments of
                                    // an inline box with no inline
                                    // content at all still generate
                                    // line boxes when the box was
                                    // decorated on both inline sides
                                    // (whitespace-present-1a/1b).
                                    && (any_frag_content
                                        || !both_inline_sides_decorated);
                                if !empty_no_inline_extras {
                                    out.push(frag);
                                }
                            }
                        }
                    }
                }
            } else {
                let mut child = child;
                split_block_in_inline(&mut child);
                out.push(child);
            }
        }
        b.children = out;
    } else {
        for child in &mut b.children {
            split_block_in_inline(child);
        }
    }
}

/// A raw length that is certainly zero ("0", "0px", "0%", ...).
fn raw_len_is_zero(raw: &str) -> bool {
    let t = raw.trim();
    let num: String = t
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-' || *c == '+')
        .collect();
    num.parse::<f32>().map(|v| v == 0.0).unwrap_or(false)
}

/// Used border width on a side: zero when the style is
/// none/hidden, whatever width was specified.
fn border_side_is_zero(styles: &LayoutStyles, side: usize) -> bool {
    matches!(styles.border_style[side].as_str(), "none" | "hidden")
        || raw_len_is_zero(&styles.border_width[side])
}

fn has_box_decoration(styles: &LayoutStyles) -> bool {
    styles.background_color.is_some()
        || styles.background_layers.iter().any(|l| l.has_image())
        || styles.padding.iter().any(|p| !raw_len_is_zero(p))
        || styles.margin.iter().any(|m| !raw_len_is_zero(m) && m != "auto")
        || (0..4).any(|i| !border_side_is_zero(styles, i))
        || styles.position != Position::Static
        || styles.width.is_some()
        || styles.height.is_some()
}

pub fn text_content(elem: &Element) -> String {
    let mut out = String::new();
    for child in &elem.children {
        match child {
            Node::Text(t) => out.push_str(t),
            Node::Element(e) => out.push_str(&text_content(e)),
            _ => {}
        }
    }
    out
}

fn build_svg<'a>(
    element: &'a Element,
    cascade: &Cascade,
    ancestors: &mut Vec<ElemCtx<'a>>,
    ctx_elem: ElemCtx<'a>,
    vars: &mut Vec<(String, String)>,
) -> SvgNode {
    let decls = cascade.declarations_for(ancestors, &ctx_elem, vars);
    let mut node = SvgNode {
        tag: element.tag.clone(),
        attrs: element.attributes.clone(),
        children: Vec::new(),
        text: String::new(),
        styles: decls,
    };
    let elem_children: Vec<&Element> = element
        .children
        .iter()
        .filter_map(|c| match c {
            Node::Element(e) => Some(e),
            _ => None,
        })
        .collect();
    let mut idx = 0usize;
    ancestors.push(ctx_elem);
    for child in &element.children {
        match child {
            Node::Element(e) => {
                let child_ctx = ElemCtx {
                    element: e,
                    index: idx,
                    sibling_count: elem_children.len(),
                    type_index: elem_children[..idx].iter().filter(|s| s.tag == e.tag).count(),
                    type_count: elem_children.iter().filter(|s| s.tag == e.tag).count(),
                    path: "",
                };
                idx += 1;
                node.children.push(build_svg(e, cascade, ancestors, child_ctx, vars));
            }
            Node::Text(t) => node.text.push_str(t),
            _ => {}
        }
    }
    ancestors.pop();
    node
}

// ---------------------------------------------------------------------
// Style computation (UA defaults + author cascade)
// ---------------------------------------------------------------------

fn default_display(tag: &str) -> BoxType {
    match tag {
        "head" | "script" | "style" | "meta" | "link" | "title" | "base" | "template"
        | "noscript" | "param" | "source" | "track" | "col" | "area" | "map" | "datalist" => {
            BoxType::None
        }
        "span" | "a" | "em" | "strong" | "code" | "b" | "i" | "u" | "s" | "small" | "sub"
        | "sup" | "label" | "abbr" | "cite" | "q" | "kbd" | "samp" | "var" | "time" | "mark"
        | "ins" | "del" | "dfn" | "data" | "wbr" | "bdo" | "bdi" | "ruby" | "rt" | "rp"
        | "mi" | "mn" | "mo" | "mtext" | "mspace" | "annotation" | "br" => BoxType::Inline,
        "img" | "input" | "button" | "select" | "textarea" | "svg" | "canvas" | "video"
        | "audio" | "iframe" | "embed" | "object" | "math" | "progress" | "meter" => {
            BoxType::InlineBlock
        }
        "table" => BoxType::Table,
        _ => BoxType::Block,
    }
}

fn compute_styles(
    element: &Element,
    inherited: &LayoutStyles,
    decls: &[(String, String)],
    ctx: &Ctx,
) -> LayoutStyles {
    let mut styles = LayoutStyles::inherited_from(inherited);
    styles.display = default_display(&element.tag);
    styles.table_cell = matches!(element.tag.as_str(), "td" | "th");
    styles.table_row = element.tag == "tr";
    styles.table_caption = element.tag == "caption";
    styles.table_section = matches!(element.tag.as_str(), "thead" | "tbody" | "tfoot");
    apply_ua_defaults(element, inherited, &mut styles);
    // Presentational attributes (below author CSS).
    if element.get_attr("hidden").is_some() {
        styles.display = BoxType::None;
    }
    if element.tag == "input"
        && element.get_attr("type").map(|t| t.eq_ignore_ascii_case("hidden")).unwrap_or(false)
    {
        styles.display = BoxType::None;
    }
    if element.tag == "object"
        && element.get_attr("data").map(|d| d.trim().is_empty()).unwrap_or(true)
    {
        // No resource: fallback content, ordinary inline box
        // (author display below still overrides).
        styles.display = BoxType::Inline;
    }
    if let Some(bg) = element.get_attr("bgcolor") {
        styles.background_color = parse_color(bg);
    }
    if let Some(c) = element.get_attr("color") {
        if let Some(col) = parse_color(c) {
            styles.color = Some(col);
        }
    }
    if let Some(align) = element.get_attr("align") {
        styles.text_align = parse_text_align(align, styles.text_align);
    }
    // Dimension attributes map to the CSS width/height
    // properties as presentational hints (author CSS below
    // overrides them): img included, pixel values as well as
    // percentages — <img width="160" height="16"> of a 15x15
    // image displays 160x16, and width="100%" height="15"
    // is 15 tall, not ratio-transferred from the full width.
    // (The pair also gives the aspect ratio before load;
    // intrinsic_ratio falls back to it when no image decoded.)
    if matches!(element.tag.as_str(), "img" | "svg" | "iframe" | "table" | "td" | "th" | "col") {
        if let Some(w) = element.get_attr("width") {
            styles.width = Some(attr_length(w));
        }
        if let Some(h) = element.get_attr("height") {
            styles.height = Some(attr_length(h));
        }
    }
    // canvas/video width+height attributes are the intrinsic
    // dimensions (and aspect ratio), not CSS width/height: a CSS
    // height must transfer to width through the ratio.
    if matches!(element.tag.as_str(), "canvas" | "video") {
        if let (Some(w), Some(h)) = (element.get_attr("width"), element.get_attr("height")) {
            if let (Ok(w), Ok(h)) = (w.trim().parse::<f32>(), h.trim().parse::<f32>()) {
                if w > 0.0 && h > 0.0 {
                    styles.aspect_ratio = Some(w / h);
                }
            }
        }
    }
    if element.tag == "font" {
        if let Some(size) = element.get_attr("size") {
            let px = match size.trim() {
                "1" => 10.0, "2" => 13.0, "3" => 16.0, "4" => 18.0,
                "5" => 24.0, "6" => 32.0, "7" => 48.0,
                _ => 16.0,
            };
            styles.font_size = px;
        }
        if let Some(face) = element.get_attr("face") {
            styles.font_family = String::from(face);
        }
    }
    if element.tag == "center" {
        styles.text_align = TextAlign::Center;
    }
    if element.tag == "br" {
        if let Some(clear) = element.get_attr("clear") {
            styles.clear = match clear.trim().to_ascii_lowercase().as_str() {
                "all" | "both" => String::from("both"),
                "left" => String::from("left"),
                "right" => String::from("right"),
                _ => String::new(),
            };
        }
    }
    // dir attribute (HTML): rtl/ltr/auto. auto = first strong
    // character of the element's text. <bdi> defaults to auto,
    // <bdo> is bidi-override in its dir direction. Author CSS
    // `direction` (applied below) wins over the attribute.
    let dir_attr = element.get_attr("dir").map(|d| d.trim().to_ascii_lowercase());
    match dir_attr.as_deref() {
        Some("rtl") => styles.direction_rtl = true,
        Some("ltr") => styles.direction_rtl = false,
        Some("auto") => {
            if let Some(rtl) =
                crate::drivers::vesa::bidi::first_strong_rtl(&text_content(element))
            {
                styles.direction_rtl = rtl;
            }
        }
        _ => {
            if element.tag == "bdi" {
                if let Some(rtl) =
                    crate::drivers::vesa::bidi::first_strong_rtl(&text_content(element))
                {
                    styles.direction_rtl = rtl;
                }
            }
        }
    }
    if element.tag == "bdo" {
        styles.bidi_override = true;
    }

    // Logical properties (block-size, margin-inline-start, ...)
    // map through the element's own writing-mode/direction,
    // wherever in the cascade they are declared.
    for (prop, val) in decls {
        if prop == "writing-mode" || prop == "direction" {
            apply_declaration(&mut styles, prop, val, inherited, ctx);
        }
    }
    for (prop, val) in decls {
        apply_declaration(&mut styles, prop, val, inherited, ctx);
    }
    rewrite_ahem_ch(&mut styles);
    // position:absolute/fixed blockifies; float blockifies.
    if matches!(styles.position, Position::Absolute | Position::Fixed) {
        if matches!(styles.display, BoxType::Inline | BoxType::InlineBlock) {
            // Static position is that of the hypothetical
            // inline-level box, before blockification.
            styles.was_inline = true;
        }
        styles.display = match styles.display {
            BoxType::Inline | BoxType::InlineBlock => BoxType::Block,
            BoxType::InlineTable => BoxType::Table,
            BoxType::InlineFlex => BoxType::Flex,
            BoxType::InlineGrid => BoxType::Grid,
            other => other,
        };
    }
    if styles.float != Float::None {
        styles.display = match styles.display {
            BoxType::Inline => BoxType::Block,
            BoxType::InlineTable => BoxType::Table,
            other => other,
        };
    }
    styles
}

/// In Ahem 1ch == 1em (the '0' glyph advances 1em); rewrite
/// ch units in length fields to em once the used font family
/// is known, since length evaluation has no family context.
fn rewrite_ahem_ch(styles: &mut LayoutStyles) {
    if !is_ahem_family(&styles.font_family) {
        return;
    }
    fn rw(v: &str) -> String {
        let b = v.as_bytes();
        let mut out = String::with_capacity(v.len());
        let mut i = 0;
        while i < b.len() {
            if (b[i] == b'c' || b[i] == b'C')
                && i + 1 < b.len() && (b[i + 1] == b'h' || b[i + 1] == b'H')
                && i > 0 && (b[i - 1].is_ascii_digit() || b[i - 1] == b'.')
                && (i + 2 >= b.len() || !b[i + 2].is_ascii_alphabetic())
            {
                out.push_str("em");
                i += 2;
            } else {
                out.push(b[i] as char);
                i += 1;
            }
        }
        out
    }
    for slot in [
        &mut styles.top, &mut styles.right, &mut styles.bottom, &mut styles.left,
        &mut styles.width, &mut styles.height,
        &mut styles.min_width, &mut styles.max_width,
        &mut styles.min_height, &mut styles.max_height,
        &mut styles.border_radius, &mut styles.row_gap, &mut styles.column_gap,
        &mut styles.flex_basis, &mut styles.grid_template_columns,
        &mut styles.grid_template_rows, &mut styles.grid_auto_columns,
        &mut styles.grid_auto_rows, &mut styles.column_width,
        &mut styles.vertical_align_len, &mut styles.text_indent,
        &mut styles.line_height_len,
    ] {
        if let Some(v) = slot {
            *v = rw(v);
        }
    }
    for arr in [&mut styles.margin, &mut styles.padding, &mut styles.border_width] {
        for v in arr.iter_mut() {
            *v = rw(v);
        }
    }
}

fn attr_length(v: &str) -> String {
    let v = v.trim();
    if v.ends_with('%') || v.ends_with("px") {
        String::from(v)
    } else {
        alloc::format!("{}px", v)
    }
}

fn apply_ua_defaults(element: &Element, inherited: &LayoutStyles, styles: &mut LayoutStyles) {
    let tag = element.tag.as_str();
    let set_margin = |styles: &mut LayoutStyles, v: &str| {
        styles.margin = [String::from(v), String::from("0"), String::from(v), String::from("0")];
    };
    if tag == "br" {
        if let Some(c) = element.get_attr("clear") {
            styles.clear = String::from(match c {
                "all" => "both",
                "left" => "left",
                "right" => "right",
                _ => "none",
            });
        }
    }
    match tag {
        "body" => styles.margin = [String::from("8px"), String::from("8px"), String::from("8px"), String::from("8px")],
        "p" | "ul" | "ol" | "dl" | "blockquote" | "figure" | "pre" | "form"
        | "address" | "details" => set_margin(styles, "1em"),
        "h1" => {
            styles.font_size = inherited.font_size * 2.0;
            styles.font_weight = FontWeight::Bold;
            set_margin(styles, "0.67em");
        }
        "h2" => {
            styles.font_size = inherited.font_size * 1.5;
            styles.font_weight = FontWeight::Bold;
            set_margin(styles, "0.83em");
        }
        "h3" => {
            styles.font_size = inherited.font_size * 1.17;
            styles.font_weight = FontWeight::Bold;
            set_margin(styles, "1em");
        }
        "h4" => {
            styles.font_weight = FontWeight::Bold;
            set_margin(styles, "1.33em");
        }
        "h5" => {
            styles.font_size = inherited.font_size * 0.83;
            styles.font_weight = FontWeight::Bold;
            set_margin(styles, "1.67em");
        }
        "h6" => {
            styles.font_size = inherited.font_size * 0.67;
            styles.font_weight = FontWeight::Bold;
            set_margin(styles, "2.33em");
        }
        "dd" => styles.margin[3] = String::from("40px"),
        "hr" => {
            set_margin(styles, "0.5em");
            styles.border_width[0] = String::from("1px");
            styles.border_style[0] = String::from("solid");
            styles.border_color[0] = Some(Color::gray());
            styles.height = Some(String::from("0px"));
        }
        "code" | "kbd" | "samp" => {
            styles.font_family = String::from("monospace");
        }
        "b" | "strong" | "th" => styles.font_weight = FontWeight::Bold,
        "i" | "em" | "cite" | "dfn" | "var" | "mi" => styles.font_style_italic = true,
        "u" | "ins" => styles.text_underline = true,
        "s" | "del" | "strike" => styles.text_strike = true,
        "a" => {
            if element.get_attr("href").is_some() {
                styles.color = Some(Color { r: 0, g: 0, b: 238, a: 255 });
                styles.text_underline = true;
            }
        }
        "small" | "sub" | "sup" => {
            styles.font_size = inherited.font_size * 0.83;
            if tag == "sub" {
                styles.vertical_align = VerticalAlign::Sub;
            }
            if tag == "sup" {
                styles.vertical_align = VerticalAlign::Super;
            }
        }
        "mark" => {
            styles.background_color = Some(Color { r: 255, g: 255, b: 0, a: 255 });
            styles.color = Some(Color::black());
        }
        "caption" => styles.text_align = TextAlign::Center,
        "button" => {
            styles.box_sizing_border = true;
            styles.background_color = Some(Color { r: 239, g: 239, b: 239, a: 255 });
            styles.border_width = core::array::from_fn(|_| String::from("1px"));
            styles.border_style = core::array::from_fn(|_| String::from("solid"));
            styles.border_color = [Some(Color { r: 118, g: 118, b: 118, a: 255 }); 4];
            styles.padding = [String::from("1px"), String::from("6px"), String::from("1px"), String::from("6px")];
            styles.text_align = TextAlign::Center;
            styles.border_radius = Some(String::from("3px"));
        }
        "input" | "select" | "textarea" => {
            // Textarea keeps content-box UA sizing
            // (flexbox-basic-textarea-horiz-001 arithmetic).
            styles.box_sizing_border = tag != "textarea";
            let kind = element.get_attr("type").unwrap_or("text");
            if !(tag == "input" && matches!(kind, "checkbox" | "radio" | "range" | "color")) {
                styles.background_color = Some(Color::white());
                styles.border_width = core::array::from_fn(|_| String::from("1px"));
                styles.border_style = core::array::from_fn(|_| String::from("solid"));
                styles.border_color = [Some(Color { r: 118, g: 118, b: 118, a: 255 }); 4];
                styles.padding = [String::from("2px"), String::from("4px"), String::from("2px"), String::from("4px")];
            }
            if tag == "select" {
                styles.padding[1] = String::from("2px");
            }
        }
        "mo" => {
            styles.padding[1] = String::from("0.22em");
            styles.padding[3] = String::from("0.22em");
        }
        _ => {}
    }
    // Overlapping UA rules (a tag can need several).
    match tag {
        "ul" | "ol" => styles.padding[3] = String::from("40px"),
        "blockquote" | "figure" => {
            styles.margin[1] = String::from("40px");
            styles.margin[3] = String::from("40px");
        }
        "pre" => {
            styles.font_family = String::from("monospace");
            styles.white_space = WhiteSpace::Pre;
        }
        // UA stylesheet: nobr { white-space: nowrap }.
        "nobr" => styles.white_space = WhiteSpace::Nowrap,
        "th" => {
            styles.vertical_align = VerticalAlign::Middle;
            styles.text_align = TextAlign::Center;
            let pad = styles.cell_padding.unwrap_or(1.0);
            styles.padding = core::array::from_fn(|_| alloc::format!("{}px", pad));
        }
        "td" => {
            styles.vertical_align = VerticalAlign::Middle;
            let pad = styles.cell_padding.unwrap_or(1.0);
            styles.padding = core::array::from_fn(|_| alloc::format!("{}px", pad));
        }
        "table" => {
            styles.border_spacing = 2.0;
            if let Some(v) = element.get_attr("cellspacing")
                .and_then(|v| v.trim().parse::<f32>().ok())
            {
                styles.border_spacing = v;
            }
            if let Some(v) = element.get_attr("cellpadding")
                .and_then(|v| v.trim().parse::<f32>().ok())
            {
                styles.cell_padding = Some(v);
            }
        }
        "fieldset" => {
            styles.margin = [String::from("0"), String::from("2px"), String::from("0"), String::from("2px")];
            styles.padding = [String::from("0.35em"), String::from("0.75em"), String::from("0.625em"), String::from("0.75em")];
            styles.border_width = core::array::from_fn(|_| String::from("2px"));
            styles.border_style = core::array::from_fn(|_| String::from("groove"));
            styles.border_color = [Some(Color::gray()); 4];
        }
        _ => {}
    }
}

fn parse_text_align(v: &str, fallback: TextAlign) -> TextAlign {
    match v.trim().to_ascii_lowercase().as_str() {
        "center" | "-webkit-center" => TextAlign::Center,
        "right" => TextAlign::Right,
        "end" => TextAlign::End,
        "justify" => TextAlign::Justify,
        "left" => TextAlign::Left,
        "start" => TextAlign::Start,
        _ => fallback,
    }
}

pub fn parse_color(s: &str) -> Option<Color> {
    css::Color::parse(s).map(Color::from_css)
}

/// Split a function token `name(inner)`; name lowercased.
fn fn_inner(tok: &str) -> Option<(String, String)> {
    let open = tok.find('(')?;
    if !tok.trim_end().ends_with(')') {
        return None;
    }
    let name = tok[..open].trim().to_ascii_lowercase();
    Some((name, String::from(&tok[open + 1..tok.trim_end().len() - 1])))
}

/// Parse gradient colour stops from comma-separated parts.
/// A part is `<color> [pos [pos]]`; a bare position is a
/// colour hint (ignored: interpolation stays linear).
fn parse_grad_stops(parts: &[String]) -> Vec<GradStop> {
    let mut stops = Vec::new();
    for part in parts {
        let toks = css::split_value_tokens(part.trim());
        if toks.is_empty() {
            continue;
        }
        let mut color: Option<Color> = None;
        let mut positions: Vec<GradPos> = Vec::new();
        for tok in &toks {
            let low = tok.to_ascii_lowercase();
            if color.is_none() {
                if let Some(c) = parse_color(tok) {
                    color = Some(c);
                    continue;
                }
                if low == "currentcolor" {
                    color = Some(Color::black());
                    continue;
                }
            }
            if let Some(pc) = low.strip_suffix('%') {
                if let Ok(v) = pc.parse::<f32>() {
                    positions.push(GradPos::Fraction(v / 100.0));
                    continue;
                }
            }
            if low.ends_with("deg") || low.ends_with("turn")
                || low.ends_with("rad") || low.ends_with("grad")
            {
                positions.push(GradPos::Fraction(parse_angle(&low) / 360.0));
                continue;
            }
            // Length position (px/em/calc()/0).
            if css::parse_length_token(tok).is_some() || low.starts_with("calc(") {
                positions.push(GradPos::Length(tok.clone()));
            }
        }
        if let Some(color) = color {
            if positions.is_empty() {
                stops.push(GradStop { color, pos: None });
            } else {
                for pos in positions {
                    stops.push(GradStop { color, pos: Some(pos) });
                }
            }
        }
    }
    stops
}

fn parse_linear_gradient(inner: &str, repeating: bool) -> Option<Gradient> {
    let parts = css::split_top_level(inner, ',');
    let mut angle = 180.0f32;
    let mut corner: Option<(f32, f32)> = None;
    let mut start = 0usize;
    if let Some(first) = parts.first() {
        let plow = first.trim().to_ascii_lowercase();
        if let Some(rest) = plow.strip_prefix("to ") {
            let rest = rest.trim();
            let (dx, dy) = match rest {
                "top" => (0.0, -1.0),
                "right" => (1.0, 0.0),
                "bottom" => (0.0, 1.0),
                "left" => (-1.0, 0.0),
                "top right" | "right top" => (1.0, -1.0),
                "bottom right" | "right bottom" => (1.0, 1.0),
                "bottom left" | "left bottom" => (-1.0, 1.0),
                "top left" | "left top" => (-1.0, -1.0),
                _ => (0.0, 1.0),
            };
            if dx != 0.0 && dy != 0.0 {
                corner = Some((dx, dy));
            }
            angle = match (dx, dy) {
                (0.0, -1.0) => 0.0,
                (1.0, 0.0) => 90.0,
                (0.0, 1.0) => 180.0,
                (-1.0, 0.0) => 270.0,
                (1.0, -1.0) => 45.0,
                (1.0, 1.0) => 135.0,
                (-1.0, 1.0) => 225.0,
                _ => 315.0,
            };
            start = 1;
        } else if plow.ends_with("deg") || plow.ends_with("turn")
            || plow.ends_with("rad") || plow.ends_with("grad")
        {
            angle = parse_angle(&plow);
            start = 1;
        }
    }
    let stops = parse_grad_stops(&parts[start.min(parts.len())..]);
    if stops.is_empty() {
        return None;
    }
    Some(Gradient {
        from: stops.first().unwrap().color,
        to: stops.last().unwrap().color,
        angle,
        stops,
        repeating,
        corner,
    })
}

/// Parse a `<bg-position>` token list (1-4 tokens) into (x, y).
fn parse_bg_position(toks: &[String]) -> (BgPos, BgPos) {
    let mut x: Option<BgPos> = None;
    let mut y: Option<BgPos> = None;
    let mut i = 0usize;
    // Length/percentage tokens queue for axis assignment.
    let mut pending: Vec<BgPos> = Vec::new();
    while i < toks.len() {
        let low = toks[i].to_ascii_lowercase();
        match low.as_str() {
            "left" | "right" => {
                let base = if low == "left" { 0.0 } else { 1.0 };
                // Optional offset follows (`right 10px`).
                if i + 1 < toks.len()
                    && (css::parse_length_token(&toks[i + 1]).is_some()
                        || toks[i + 1].to_ascii_lowercase().starts_with("calc("))
                    && !matches!(toks[i + 1].to_ascii_lowercase().as_str(),
                        "top" | "bottom" | "center" | "left" | "right")
                {
                    let off = toks[i + 1].clone();
                    x = Some(if base == 0.0 {
                        BgPos::Length(off)
                    } else {
                        BgPos::FromEnd(off)
                    });
                    i += 2;
                } else {
                    x = Some(BgPos::Fraction(base));
                    i += 1;
                }
            }
            "top" | "bottom" => {
                let base = if low == "top" { 0.0 } else { 1.0 };
                if i + 1 < toks.len()
                    && (css::parse_length_token(&toks[i + 1]).is_some()
                        || toks[i + 1].to_ascii_lowercase().starts_with("calc("))
                    && !matches!(toks[i + 1].to_ascii_lowercase().as_str(),
                        "top" | "bottom" | "center" | "left" | "right")
                {
                    let off = toks[i + 1].clone();
                    y = Some(if base == 0.0 {
                        BgPos::Length(off)
                    } else {
                        BgPos::FromEnd(off)
                    });
                    i += 2;
                } else {
                    y = Some(BgPos::Fraction(base));
                    i += 1;
                }
            }
            "center" => {
                pending.push(BgPos::Fraction(0.5));
                i += 1;
            }
            _ => {
                if let Some(pc) = low.strip_suffix('%') {
                    if let Ok(v) = pc.parse::<f32>() {
                        pending.push(BgPos::Fraction(v / 100.0));
                    }
                } else if css::parse_length_token(&toks[i]).is_some()
                    || low.starts_with("calc(")
                {
                    pending.push(BgPos::Length(toks[i].clone()));
                }
                i += 1;
            }
        }
    }
    for pos in pending {
        if x.is_none() {
            x = Some(pos);
        } else if y.is_none() {
            y = Some(pos);
        }
    }
    (
        x.unwrap_or(BgPos::Fraction(0.5)),
        y.unwrap_or(BgPos::Fraction(0.5)),
    )
}

fn parse_radial_gradient(inner: &str, repeating: bool) -> Option<RadialGradient> {
    let parts = css::split_top_level(inner, ',');
    let mut circle = false;
    let mut size = RadialSize::FarthestCorner;
    let mut radii: Option<(String, Option<String>)> = None;
    let mut pos = (BgPos::Fraction(0.5), BgPos::Fraction(0.5));
    let mut start = 0usize;
    if let Some(first) = parts.first() {
        let toks = css::split_value_tokens(first.trim());
        let lows: Vec<String> = toks.iter().map(|t| t.to_ascii_lowercase()).collect();
        let is_prelude = lows.iter().any(|t| {
            matches!(t.as_str(),
                "circle" | "ellipse" | "closest-side" | "farthest-side"
                | "closest-corner" | "farthest-corner" | "at")
        }) || (toks.len() >= 1
            && parse_color(&toks[0]).is_none()
            && css::parse_length_token(&toks[0]).is_some());
        if is_prelude {
            start = 1;
            let mut lengths: Vec<String> = Vec::new();
            let mut i = 0usize;
            while i < toks.len() {
                match lows[i].as_str() {
                    "circle" => circle = true,
                    "ellipse" => circle = false,
                    "closest-side" => size = RadialSize::ClosestSide,
                    "farthest-side" => size = RadialSize::FarthestSide,
                    "closest-corner" => size = RadialSize::ClosestCorner,
                    "farthest-corner" => size = RadialSize::FarthestCorner,
                    "at" => {
                        pos = parse_bg_position(&toks[i + 1..]);
                        break;
                    }
                    _ => {
                        if css::parse_length_token(&toks[i]).is_some()
                            || lows[i].starts_with("calc(")
                        {
                            lengths.push(toks[i].clone());
                        }
                    }
                }
                i += 1;
            }
            if !lengths.is_empty() {
                circle = lengths.len() == 1;
                radii = Some((lengths[0].clone(), lengths.get(1).cloned()));
            }
        }
    }
    let stops = parse_grad_stops(&parts[start.min(parts.len())..]);
    if stops.is_empty() {
        return None;
    }
    Some(RadialGradient { stops, repeating, circle, size, radii, pos })
}

fn parse_conic_gradient(inner: &str, repeating: bool) -> Option<ConicGradient> {
    let parts = css::split_top_level(inner, ',');
    let mut from_angle = 0.0f32;
    let mut pos = (BgPos::Fraction(0.5), BgPos::Fraction(0.5));
    let mut start = 0usize;
    if let Some(first) = parts.first() {
        let toks = css::split_value_tokens(first.trim());
        let lows: Vec<String> = toks.iter().map(|t| t.to_ascii_lowercase()).collect();
        if lows.iter().any(|t| t == "from" || t == "at") {
            start = 1;
            let mut i = 0usize;
            while i < toks.len() {
                match lows[i].as_str() {
                    "from" => {
                        if i + 1 < toks.len() {
                            from_angle = parse_angle(&lows[i + 1]);
                            i += 1;
                        }
                    }
                    "at" => {
                        pos = parse_bg_position(&toks[i + 1..]);
                        break;
                    }
                    _ => {}
                }
                i += 1;
            }
        }
    }
    let stops = parse_grad_stops(&parts[start.min(parts.len())..]);
    if stops.is_empty() {
        return None;
    }
    Some(ConicGradient { stops, repeating, from_angle, pos })
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut table = [255u8; 256];
    for (i, c) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
        .iter()
        .enumerate()
    {
        table[*c as usize] = i as u8;
    }
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut nbits = 0u32;
    for &b in s.as_bytes() {
        if b == b'=' {
            break;
        }
        let v = table[b as usize];
        if v == 255 {
            continue;
        }
        acc = (acc << 6) | v as u32;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push((acc >> nbits) as u8);
        }
    }
    Some(out)
}

fn percent_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && (bytes[i + 1] as char).is_ascii_hexdigit()
            && (bytes[i + 2] as char).is_ascii_hexdigit()
        {
            let hex = core::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("0");
            out.push(u8::from_str_radix(hex, 16).unwrap_or(b'%'));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// Decoded image from `content: url(data:...)`, if any.
fn content_image(
    styles: &LayoutStyles,
) -> Option<alloc::sync::Arc<crate::browser::image::Image>> {
    let content = styles.content.as_ref()?;
    let low = content.to_ascii_lowercase();
    let pos = low.find("url(")?;
    let inner = content[pos + 4..]
        .trim_start()
        .trim_start_matches(|c| c == '"' || c == '\'');
    let end = inner
        .find(|c| c == ')' || c == '"' || c == '\'')
        .unwrap_or(inner.len());
    decode_data_url(inner[..end].trim())
}

/// Decode a data: URL image (the only url() layout can paint:
/// there is no fetch in the layout engine).
fn decode_data_url(url: &str) -> Option<alloc::sync::Arc<crate::browser::image::Image>> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let bytes = if meta.to_ascii_lowercase().ends_with(";base64") {
        base64_decode(data)?
    } else {
        percent_decode(data)
    };
    crate::browser::image::decode(&bytes)
        .ok()
        .map(alloc::sync::Arc::new)
}

fn parse_bg_image(tok: &str) -> BgImage {
    let tok = tok.trim();
    let low = tok.to_ascii_lowercase();
    if low == "none" || tok.is_empty() {
        return BgImage::None;
    }
    if let Some((name, inner)) = fn_inner(tok) {
        let name = name
            .strip_prefix("-webkit-")
            .or_else(|| name.strip_prefix("-moz-"))
            .unwrap_or(&name)
            .to_string();
        match name.as_str() {
            "linear-gradient" => {
                if let Some(g) = parse_linear_gradient(&inner, false) {
                    return BgImage::Linear(g);
                }
            }
            "repeating-linear-gradient" => {
                if let Some(g) = parse_linear_gradient(&inner, true) {
                    return BgImage::Linear(g);
                }
            }
            "radial-gradient" => {
                if let Some(g) = parse_radial_gradient(&inner, false) {
                    return BgImage::Radial(g);
                }
            }
            "repeating-radial-gradient" => {
                if let Some(g) = parse_radial_gradient(&inner, true) {
                    return BgImage::Radial(g);
                }
            }
            "conic-gradient" => {
                if let Some(g) = parse_conic_gradient(&inner, false) {
                    return BgImage::Conic(g);
                }
            }
            "repeating-conic-gradient" => {
                if let Some(g) = parse_conic_gradient(&inner, true) {
                    return BgImage::Conic(g);
                }
            }
            "url" => {
                let url = inner
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .trim();
                return BgImage::Url(decode_data_url(url));
            }
            "image-set" | "-webkit-image-set" => {
                // First candidate image wins.
                for part in css::split_top_level(&inner, ',') {
                    for t in css::split_value_tokens(part.trim()) {
                        let img = parse_bg_image(&t);
                        if !matches!(img, BgImage::None) {
                            return img;
                        }
                    }
                }
            }
            "cross-fade" => {
                for part in css::split_top_level(&inner, ',') {
                    for t in css::split_value_tokens(part.trim()) {
                        let img = parse_bg_image(&t);
                        if !matches!(img, BgImage::None) {
                            return img;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    BgImage::None
}

fn is_bg_image_token(tok: &str) -> bool {
    let low = tok.to_ascii_lowercase();
    low == "none"
        || low.starts_with("url(")
        || low.contains("gradient(")
        || low.starts_with("image-set(")
        || low.starts_with("-webkit-image-set(")
        || low.starts_with("cross-fade(")
        || low.starts_with("element(")
        || low.starts_with("image(")
}

fn parse_bg_size_value(v: &str) -> BgSize {
    let toks = css::split_value_tokens(v.trim());
    match toks.first().map(|t| t.to_ascii_lowercase()).as_deref() {
        Some("cover") => BgSize::Cover,
        Some("contain") => BgSize::Contain,
        _ => {
            let comp = |t: Option<&String>| -> Option<String> {
                t.filter(|t| !t.eq_ignore_ascii_case("auto")).cloned()
            };
            BgSize::Explicit(comp(toks.first()), comp(toks.get(1)))
        }
    }
}

fn parse_bg_repeat_value(v: &str) -> (BgRepeat, BgRepeat) {
    let toks: Vec<String> = css::split_value_tokens(v.trim())
        .iter()
        .map(|t| t.to_ascii_lowercase())
        .collect();
    let one = |t: &str| match t {
        "no-repeat" => BgRepeat::NoRepeat,
        "space" => BgRepeat::Space,
        "round" => BgRepeat::Round,
        _ => BgRepeat::Repeat,
    };
    match toks.first().map(|t| t.as_str()) {
        Some("repeat-x") => (BgRepeat::Repeat, BgRepeat::NoRepeat),
        Some("repeat-y") => (BgRepeat::NoRepeat, BgRepeat::Repeat),
        Some(first) => (
            one(first),
            toks.get(1).map(|t| one(t)).unwrap_or_else(|| one(first)),
        ),
        None => (BgRepeat::Repeat, BgRepeat::Repeat),
    }
}

fn parse_bg_box_value(v: &str) -> Option<BgBox> {
    match v.trim().to_ascii_lowercase().as_str() {
        "border-box" => Some(BgBox::Border),
        "padding-box" => Some(BgBox::Padding),
        "content-box" => Some(BgBox::Content),
        "text" => Some(BgBox::Text),
        _ => None,
    }
}

/// Ensure at least one layer exists so longhands that precede
/// background-image in the cascade still stick.
fn bg_layers_mut(styles: &mut LayoutStyles) -> &mut Vec<BgLayer> {
    if styles.background_layers.is_empty() {
        styles.background_layers.push(BgLayer::new(BgImage::None));
    }
    &mut styles.background_layers
}

/// Apply a comma-list longhand cyclically across layers.
fn apply_bg_list<F: Fn(&mut BgLayer, &str)>(
    styles: &mut LayoutStyles,
    value: &str,
    apply: F,
) {
    let parts = css::split_top_level(value, ',');
    if parts.is_empty() {
        return;
    }
    // The layer count is set by background-image; other lists
    // repeat/truncate to match. If this list is longer than the
    // current layers and no image has been set yet, keep the
    // extra layers (a later background-image truncates).
    let layers = bg_layers_mut(styles);
    if layers.len() == 1
        && !layers[0].has_image()
        && parts.len() > 1
    {
        while layers.len() < parts.len() {
            layers.push(BgLayer::new(BgImage::None));
        }
    }
    for (i, layer) in layers.iter_mut().enumerate() {
        apply(layer, parts[i % parts.len()].trim());
    }
}

/// Parse the `background` shorthand: resets colour and every
/// layer longhand, then applies each comma-separated layer.
/// Returns the final-layer colour, if any.
fn parse_background_shorthand(
    styles: &mut LayoutStyles,
    value: &str,
) {
    styles.background_color = None;
    let mut layers: Vec<BgLayer> = Vec::new();
    for part in css::split_top_level(value, ',') {
        let mut layer = BgLayer::new(BgImage::None);
        let mut position_toks: Vec<String> = Vec::new();
        let mut size_toks: Vec<String> = Vec::new();
        let mut in_size = false;
        let mut boxes: Vec<BgBox> = Vec::new();
        // Tokenise, splitting the position/size slash. The slash
        // may be glued to neighbours (`center/cover`).
        let mut toks: Vec<String> = Vec::new();
        for tok in css::split_value_tokens(part.trim()) {
            if tok.contains('/') && !tok.contains('(') {
                let mut first = true;
                for piece in tok.split('/') {
                    if !first {
                        toks.push(String::from("/"));
                    }
                    first = false;
                    if !piece.is_empty() {
                        toks.push(String::from(piece));
                    }
                }
            } else {
                toks.push(tok);
            }
        }
        for tok in &toks {
            let low = tok.to_ascii_lowercase();
            if low == "/" {
                in_size = true;
                continue;
            }
            if in_size {
                size_toks.push(tok.clone());
                if size_toks.len() >= 2
                    || matches!(low.as_str(), "cover" | "contain")
                {
                    in_size = false;
                }
                continue;
            }
            if is_bg_image_token(tok) {
                layer.image = parse_bg_image(tok);
                continue;
            }
            match low.as_str() {
                "repeat" | "no-repeat" | "space" | "round"
                | "repeat-x" | "repeat-y" => {
                    layer.repeat = parse_bg_repeat_value(&low);
                }
                "border-box" | "padding-box" | "content-box" | "text" => {
                    if let Some(b) = parse_bg_box_value(&low) {
                        boxes.push(b);
                    }
                }
                "scroll" | "fixed" | "local" => {}
                "left" | "right" | "top" | "bottom" | "center" => {
                    position_toks.push(tok.clone());
                }
                _ => {
                    if let Some(c) = parse_color(tok) {
                        styles.background_color = Some(c);
                    } else if css::parse_length_token(tok).is_some()
                        || low.starts_with("calc(")
                    {
                        position_toks.push(tok.clone());
                    }
                }
            }
        }
        if !position_toks.is_empty() {
            layer.position = parse_bg_position(&position_toks);
        }
        if !size_toks.is_empty() {
            layer.size = parse_bg_size_value(&size_toks.join(" "));
        }
        // One <box>: origin; clip stays border-box. Two:
        // origin then clip (CSS Backgrounds 3 shorthand rules).
        if let Some(first) = boxes.first() {
            layer.origin = *first;
        }
        if let Some(second) = boxes.get(1) {
            layer.clip = *second;
        }
        layers.push(layer);
    }
    if layers.is_empty() {
        layers.push(BgLayer::new(BgImage::None));
    }
    styles.background_layers = layers;
}

fn apply_declaration(
    styles: &mut LayoutStyles,
    prop: &str,
    val: &str,
    inherited: &LayoutStyles,
    ctx: &Ctx,
) {
    let v = val.trim();
    let low = v.to_ascii_lowercase();
    if low == "inherit" {
        // Copy the parent's computed value for the properties
        // we store; naturally-inherited properties already have
        // it, this covers the rest (border, width, margins...).
        let side = |name: &str| -> Option<usize> {
            match name {
                "top" => Some(0),
                "right" => Some(1),
                "bottom" => Some(2),
                "left" => Some(3),
                _ => None,
            }
        };
        // Lengths inherit as computed values: resolve em/rem
        // against the parent font, not the child's.
        let computed = |raw: &str| -> String {
            if raw.contains('%') || sizing_keyword(raw).is_some() {
                String::from(raw)
            } else if let Some(v) = eval(raw, 0.0, inherited.font_size, ctx) {
                alloc::format!("{}px", v)
            } else {
                String::from(raw)
            }
        };
        let handled = match prop {
            "width" => { styles.width = inherited.width.clone(); true }
            "height" => { styles.height = inherited.height.clone(); true }
            "min-width" => { styles.min_width = inherited.min_width.clone(); true }
            "min-height" => { styles.min_height = inherited.min_height.clone(); true }
            "max-width" => { styles.max_width = inherited.max_width.clone(); true }
            "max-height" => { styles.max_height = inherited.max_height.clone(); true }
            "background-color" => {
                styles.background_color = inherited.background_color;
                true
            }
            "background" | "background-image" => {
                styles.background_layers = inherited.background_layers.clone();
                if prop == "background" {
                    styles.background_color = inherited.background_color;
                }
                true
            }
            "column-count" => {
                styles.column_count = inherited.column_count;
                true
            }
            "column-width" => {
                styles.column_width = inherited.column_width.clone();
                true
            }
            "column-gap" => {
                styles.column_gap = inherited.column_gap.clone();
                true
            }
            "writing-mode" => {
                styles.writing_mode = inherited.writing_mode;
                true
            }
            "direction" => {
                styles.direction_rtl = inherited.direction_rtl;
                true
            }
            "content" => {
                styles.content = inherited.content.clone();
                true
            }
            "margin-top" => { styles.margin[0] = computed(&inherited.margin[0]); true }
            "margin-right" => { styles.margin[1] = computed(&inherited.margin[1]); true }
            "margin-bottom" => { styles.margin[2] = computed(&inherited.margin[2]); true }
            "margin-left" => { styles.margin[3] = computed(&inherited.margin[3]); true }
            "padding-top" => { styles.padding[0] = computed(&inherited.padding[0]); true }
            "padding-right" => { styles.padding[1] = computed(&inherited.padding[1]); true }
            "padding-bottom" => { styles.padding[2] = computed(&inherited.padding[2]); true }
            "padding-left" => { styles.padding[3] = computed(&inherited.padding[3]); true }
            "flex-direction" => { styles.flex_direction = inherited.flex_direction; true }
            "flex-wrap" => {
                styles.flex_wrap = inherited.flex_wrap;
                styles.flex_wrap_reverse = inherited.flex_wrap_reverse;
                styles.flex_wrap_balance = inherited.flex_wrap_balance;
                true
            }
            "flex-line-count" => { styles.flex_line_count = inherited.flex_line_count; true }
            "justify-content" | "justify-items" => {
                styles.justify_content = inherited.justify_content;
                styles.justify_content_safe = inherited.justify_content_safe;
                true
            }
            "align-items" => {
                styles.align_items = inherited.align_items;
                styles.align_items_safe = inherited.align_items_safe;
                true
            }
            "align-self" => {
                styles.align_self = inherited.align_self;
                styles.align_self_safe = inherited.align_self_safe;
                true
            }
            "align-content" => {
                styles.align_content = inherited.align_content;
                styles.align_content_safe = inherited.align_content_safe;
                true
            }
            "flex-grow" => { styles.flex_grow = inherited.flex_grow; true }
            "flex-shrink" => { styles.flex_shrink = inherited.flex_shrink; true }
            "flex-basis" => { styles.flex_basis = inherited.flex_basis.clone(); true }
            "order" => { styles.order = inherited.order; true }
            "row-gap" => { styles.row_gap = inherited.row_gap.clone(); true }
            "column-gap" => { styles.column_gap = inherited.column_gap.clone(); true }
            "visibility" => {
                styles.visibility_hidden = inherited.visibility_hidden;
                styles.visibility_collapse = inherited.visibility_collapse;
                styles.visibility_collapse_specified =
                    inherited.visibility_collapse_specified;
                true
            }
            _ => {
                if let Some(rest) = prop.strip_prefix("border-") {
                    if let Some((s, kind)) = rest.rsplit_once('-') {
                        if let Some(i) = side(s) {
                            match kind {
                                "width" => styles.border_width[i] =
                                    computed(&inherited.border_width[i]),
                                "style" => styles.border_style[i] =
                                    inherited.border_style[i].clone(),
                                "color" => styles.border_color[i] =
                                    inherited.border_color[i]
                                        .or(inherited.color),
                                _ => return,
                            }
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
        };
        if handled {
            return;
        }
    }
    if low == "initial" || low == "unset" || low == "revert" {
        // Reset to initial values for the properties we store
        // (unset = inherit for inherited props, which already
        // carry the parent's value in `styles`).
        let side = match prop {
            _ if prop.starts_with("border-top-") => Some(0),
            _ if prop.starts_with("border-right-") => Some(1),
            _ if prop.starts_with("border-bottom-") => Some(2),
            _ if prop.starts_with("border-left-") => Some(3),
            _ => None,
        };
        if let Some(i) = side {
            if prop.ends_with("-width") {
                styles.border_width[i] = String::from("medium");
            } else if prop.ends_with("-style") {
                styles.border_style[i] = String::from("none");
            } else if prop.ends_with("-color") {
                styles.border_color[i] = None;
            }
            return;
        }
        match prop {
            "width" | "height" | "min-width" | "min-height"
            | "max-width" | "max-height" | "top" | "right"
            | "bottom" | "left" => {
                match prop {
                    "width" => styles.width = None,
                    "height" => styles.height = None,
                    "min-width" => styles.min_width = None,
                    "min-height" => styles.min_height = None,
                    "max-width" => styles.max_width = None,
                    "max-height" => styles.max_height = None,
                    "top" => styles.top = None,
                    "right" => styles.right = None,
                    "bottom" => styles.bottom = None,
                    _ => styles.left = None,
                }
                return;
            }
            "background-color" => {
                styles.background_color = None;
                return;
            }
            "background" => {
                styles.background_color = None;
                styles.background_layers = Vec::new();
                return;
            }
            "background-image" | "background-size"
            | "background-position" | "background-repeat"
            | "background-clip" | "background-origin" => {
                styles.background_layers = Vec::new();
                return;
            }
            "column-count" => { styles.column_count = None; return; }
            "column-width" => { styles.column_width = None; return; }
            "column-span" => { styles.column_span_all = false; return; }
            "column-fill" => { styles.column_fill_auto = false; return; }
            "writing-mode" if low == "initial" => {
                styles.writing_mode = WritingMode::HorizontalTb;
                return;
            }
            "content" => { styles.content = None; return; }
            "counter-reset" => { styles.counter_reset = None; return; }
            "counter-increment" => {
                styles.counter_increment = None;
                return;
            }
            "counter-set" => { styles.counter_set = None; return; }
            "margin-top" => { styles.margin[0] = String::from("0"); return; }
            "margin-right" => { styles.margin[1] = String::from("0"); return; }
            "margin-bottom" => { styles.margin[2] = String::from("0"); return; }
            "margin-left" => { styles.margin[3] = String::from("0"); return; }
            "padding-top" => { styles.padding[0] = String::from("0"); return; }
            "padding-right" => { styles.padding[1] = String::from("0"); return; }
            "padding-bottom" => { styles.padding[2] = String::from("0"); return; }
            "padding-left" => { styles.padding[3] = String::from("0"); return; }
            "color" if low == "initial" => {
                styles.color = Some(Color::black());
                return;
            }
            "opacity" => { styles.opacity = 1.0; return; }
            "position" => { styles.position = Position::Static; return; }
            "float" => { styles.float = Float::None; return; }
            "visibility" => {
                styles.visibility_hidden = false;
                styles.visibility_collapse = false;
                styles.visibility_collapse_specified = false;
                return;
            }
            "flex-direction" => { styles.flex_direction = FlexDirection::Row; return; }
            "flex-wrap" => {
                styles.flex_wrap = false;
                styles.flex_wrap_reverse = false;
                styles.flex_wrap_balance = false;
                return;
            }
            "flex-line-count" => { styles.flex_line_count = None; return; }
            "justify-content" | "justify-items" => {
                styles.justify_content = Justify::FlexStart;
                styles.justify_content_safe = false;
                return;
            }
            "align-items" => {
                styles.align_items = Align::Stretch;
                styles.align_items_safe = false;
                return;
            }
            "align-self" => {
                // Initial align-self is auto, not stretch: it
                // takes the container's align-items.
                styles.align_self = None;
                styles.align_self_safe = false;
                return;
            }
            "align-content" => {
                styles.align_content = Justify::Stretch;
                styles.align_content_safe = false;
                return;
            }
            "flex-grow" => { styles.flex_grow = 0.0; return; }
            "flex-shrink" => { styles.flex_shrink = 1.0; return; }
            "flex-basis" => { styles.flex_basis = None; return; }
            "order" => { styles.order = 0; return; }
            "row-gap" => { styles.row_gap = None; return; }
            "column-gap" => { styles.column_gap = None; return; }
            "vertical-align" => {
                styles.vertical_align = VerticalAlign::Baseline;
                styles.vertical_align_len = None;
                return;
            }
            "text-indent" if low == "initial" => {
                styles.text_indent = None;
                return;
            }
            _ => {}
        }
    }
    match prop {
        "display" => {
            // An unrecognised display value is an invalid
            // declaration and is dropped, leaving the UA /
            // earlier-cascade display in place (e.g.
            // display:caption does not turn <head> into a
            // block box; it stays display:none).
            let valid = matches!(low.as_str(),
                "none" | "inline" | "block" | "inline-block"
                | "flex" | "inline-flex" | "grid" | "inline-grid"
                | "table" | "inline-table" | "table-cell"
                | "table-row" | "table-caption" | "table-row-group"
                | "table-header-group" | "table-footer-group"
                | "table-column" | "table-column-group" | "contents"
                | "list-item" | "flow-root" | "run-in"
                | "-webkit-box" | "-webkit-inline-box"
                | "-webkit-flex" | "-webkit-inline-flex"
                | "-moz-box" | "-moz-inline-box")
                || {
                    // Two-value syntax: an outside keyword plus
                    // an inside keyword (optionally list-item).
                    let toks: Vec<&str> = low.split_whitespace().collect();
                    toks.len() >= 2 && toks.iter().all(|t| matches!(*t,
                        "block" | "inline" | "flow" | "flow-root"
                        | "flex" | "grid" | "list-item"))
                };
            if !valid {
                return;
            }
            // Two-value syntax: "inline flow-root", "block flex", ...
            styles.flow_root = low.contains("flow-root");
            styles.table_cell = false;
            styles.table_row = false;
            styles.table_caption = false;
            styles.table_section = false;
            styles.display_contents = false;
            styles.webkit_box = matches!(low.as_str(), "-webkit-box" | "-webkit-inline-box");
            styles.list_item = low.split_whitespace().any(|t| t == "list-item");
            styles.display = match low.as_str() {
                "none" => BoxType::None,
                "inline" => BoxType::Inline,
                "inline-block" => BoxType::InlineBlock,
                "flex" | "-webkit-box" | "-webkit-flex" | "-moz-box"
                | "block flex" => BoxType::Flex,
                "inline-flex" | "-webkit-inline-box"
                | "-webkit-inline-flex" | "-moz-inline-box"
                | "inline flex" => BoxType::InlineFlex,
                "grid" | "block grid" => BoxType::Grid,
                "inline-grid" | "inline grid" => BoxType::InlineGrid,
                "table" => BoxType::Table,
                "inline-table" => BoxType::InlineTable,
                "table-cell" => { styles.table_cell = true; BoxType::Block }
                "table-row" => { styles.table_row = true; BoxType::Block }
                "table-caption" => { styles.table_caption = true; BoxType::Block }
                "table-row-group" | "table-header-group"
                | "table-footer-group" => {
                    styles.table_section = true;
                    BoxType::Block
                }
                "table-column" | "table-column-group" => BoxType::Block,
                "contents" => {
                    styles.display_contents = true;
                    BoxType::Block
                }
                "inline flow-root" => BoxType::InlineBlock,
                _ => BoxType::Block, // block, list-item, table-row/cell, flow-root…
            };
        }
        "position" => {
            styles.position = match low.as_str() {
                "relative" => Position::Relative,
                "absolute" => Position::Absolute,
                "fixed" => Position::Fixed,
                "sticky" => Position::Sticky,
                _ => Position::Static,
            };
        }
        "top" => styles.top = opt_len(v),
        "right" => styles.right = opt_len(v),
        "bottom" => styles.bottom = opt_len(v),
        "left" => styles.left = opt_len(v),
        "width" => styles.width = opt_len(v),
        "height" => styles.height = opt_len(v),
        "min-width" => styles.min_width = opt_len(v),
        "max-width" => styles.max_width = opt_len(v),
        "min-height" => styles.min_height = opt_len(v),
        "max-height" => styles.max_height = opt_len(v),
        "margin-top" => styles.margin[0] = String::from(v),
        "margin-right" => styles.margin[1] = String::from(v),
        "margin-bottom" => styles.margin[2] = String::from(v),
        "margin-left" => styles.margin[3] = String::from(v),
        "padding-top" => styles.padding[0] = String::from(v),
        "padding-right" => styles.padding[1] = String::from(v),
        "padding-bottom" => styles.padding[2] = String::from(v),
        "padding-left" => styles.padding[3] = String::from(v),
        "border-top-width" => styles.border_width[0] = String::from(v),
        "border-right-width" => styles.border_width[1] = String::from(v),
        "border-bottom-width" => styles.border_width[2] = String::from(v),
        "border-left-width" => styles.border_width[3] = String::from(v),
        "border-top-color" => styles.border_color[0] = parse_color(v).or(styles.border_color[0]),
        "border-right-color" => styles.border_color[1] = parse_color(v).or(styles.border_color[1]),
        "border-bottom-color" => styles.border_color[2] = parse_color(v).or(styles.border_color[2]),
        "border-left-color" => styles.border_color[3] = parse_color(v).or(styles.border_color[3]),
        "border-top-style" => styles.border_style[0] = low.clone(),
        "border-right-style" => styles.border_style[1] = low.clone(),
        "border-bottom-style" => styles.border_style[2] = low.clone(),
        "border-left-style" => styles.border_style[3] = low.clone(),
        // Logical properties, mapped through writing-mode and
        // direction (horizontal-tb: inline=horizontal,
        // block=vertical; vertical modes swap the axes).
        "inline-size" | "block-size" | "min-inline-size" | "max-inline-size"
        | "min-block-size" | "max-block-size" => {
            let vertical = !matches!(styles.writing_mode, WritingMode::HorizontalTb);
            let inline_is_width = !vertical;
            let is_inline = prop.contains("inline");
            let to_width = is_inline == inline_is_width;
            let slot = match (prop.starts_with("min-"), prop.starts_with("max-"), to_width) {
                (true, _, true) => &mut styles.min_width,
                (true, _, false) => &mut styles.min_height,
                (_, true, true) => &mut styles.max_width,
                (_, true, false) => &mut styles.max_height,
                (_, _, true) => &mut styles.width,
                (_, _, false) => &mut styles.height,
            };
            *slot = opt_len(v);
        }
        "margin-inline-start" | "margin-inline-end" | "margin-block-start"
        | "margin-block-end" | "padding-inline-start" | "padding-inline-end"
        | "padding-block-start" | "padding-block-end"
        | "border-inline-start-width" | "border-inline-end-width"
        | "border-block-start-width" | "border-block-end-width"
        | "border-inline-start-style" | "border-inline-end-style"
        | "border-block-start-style" | "border-block-end-style"
        | "border-inline-start-color" | "border-inline-end-color"
        | "border-block-start-color" | "border-block-end-color"
        | "inset-inline-start" | "inset-inline-end" | "inset-block-start"
        | "inset-block-end" => {
            // Physical side index [top, right, bottom, left].
            let vertical = !matches!(styles.writing_mode, WritingMode::HorizontalTb);
            let rtl = styles.direction_rtl;
            let is_inline = prop.contains("inline");
            let is_start = prop.contains("-start");
            let side = if !vertical {
                // inline: left/right by direction; block: top/bottom.
                if is_inline {
                    if is_start == rtl { 1 } else { 3 }
                } else if is_start {
                    0
                } else {
                    2
                }
            } else {
                // vertical: inline is top/bottom (inline-start
                // at the bottom when rtl, or ltr in
                // sideways-lr), block is right/left for
                // vertical-rl/sideways-rl, left/right for lr.
                if is_inline {
                    let inline_start_is_bottom = match styles.writing_mode {
                        WritingMode::SidewaysLr => !rtl,
                        _ => rtl,
                    };
                    if is_start == inline_start_is_bottom { 2 } else { 0 }
                } else {
                    let block_start_is_right = matches!(
                        styles.writing_mode,
                        WritingMode::VerticalRl | WritingMode::SidewaysRl
                    );
                    if is_start == block_start_is_right { 1 } else { 3 }
                }
            };
            if prop.starts_with("margin-") {
                styles.margin[side] = String::from(v);
            } else if prop.starts_with("padding-") {
                styles.padding[side] = String::from(v);
            } else if prop.starts_with("border-") {
                if prop.ends_with("-style") {
                    styles.border_style[side] = low.clone();
                } else if prop.ends_with("-color") {
                    styles.border_color[side] =
                        parse_color(v).or(styles.border_color[side]);
                } else {
                    styles.border_width[side] = String::from(v);
                }
            } else {
                match side {
                    0 => styles.top = opt_len(v),
                    1 => styles.right = opt_len(v),
                    2 => styles.bottom = opt_len(v),
                    _ => styles.left = opt_len(v),
                }
            }
        }
        "margin-inline" | "margin-block" | "padding-inline" | "padding-block"
        | "inset-inline" | "inset-block" => {
            let parts = split_top_level_ws(v);
            if let Some(first) = parts.first() {
                let second = parts.get(1).unwrap_or(first);
                let (start_prop, end_prop) = match prop {
                    "margin-inline" => ("margin-inline-start", "margin-inline-end"),
                    "margin-block" => ("margin-block-start", "margin-block-end"),
                    "padding-inline" => ("padding-inline-start", "padding-inline-end"),
                    "padding-block" => ("padding-block-start", "padding-block-end"),
                    "inset-inline" => ("inset-inline-start", "inset-inline-end"),
                    _ => ("inset-block-start", "inset-block-end"),
                };
                apply_declaration(styles, start_prop, first, inherited, ctx);
                apply_declaration(styles, end_prop, second, inherited, ctx);
            }
        }
        "border-radius" => styles.border_radius = Some(String::from(v)),
        "box-sizing" => styles.box_sizing_border = low == "border-box",
        "background-color" => {
            // Colour paints below every image layer; setting it
            // must not clear the layers (and vice versa).
            if low == "transparent" {
                styles.background_color = Some(Color { r: 0, g: 0, b: 0, a: 0 });
            } else if let Some(c) = parse_color(v) {
                styles.background_color = Some(c);
            }
        }
        "background" => parse_background_shorthand(styles, v),
        "background-image" => {
            // The image list sets the layer count; other
            // longhand lists already applied carry over by index.
            let old = core::mem::take(&mut styles.background_layers);
            let mut layers: Vec<BgLayer> = Vec::new();
            for part in css::split_top_level(v, ',') {
                let mut layer = old
                    .get(layers.len())
                    .cloned()
                    .unwrap_or_else(|| BgLayer::new(BgImage::None));
                layer.image = parse_bg_image(part.trim());
                layers.push(layer);
            }
            if layers.is_empty() {
                layers.push(BgLayer::new(BgImage::None));
            }
            styles.background_layers = layers;
        }
        "background-size" => {
            apply_bg_list(styles, v, |layer, part| {
                layer.size = parse_bg_size_value(part);
            });
        }
        "background-position" | "background-position-x"
        | "background-position-y" => {
            apply_bg_list(styles, v, |layer, part| {
                let toks = css::split_value_tokens(part);
                let (x, y) = parse_bg_position(&toks);
                match prop {
                    "background-position-x" => layer.position.0 = x,
                    "background-position-y" => layer.position.1 = y,
                    _ => layer.position = (x, y),
                }
            });
        }
        "background-repeat" => {
            apply_bg_list(styles, v, |layer, part| {
                layer.repeat = parse_bg_repeat_value(part);
            });
        }
        "background-clip" => {
            apply_bg_list(styles, v, |layer, part| {
                if let Some(b) = parse_bg_box_value(part) {
                    layer.clip = b;
                }
            });
        }
        "background-origin" => {
            apply_bg_list(styles, v, |layer, part| {
                if let Some(b) = parse_bg_box_value(part) {
                    layer.origin = b;
                }
            });
        }
        "background-attachment" => {
            // scroll/fixed/local: no scrolling background support;
            // accepted and painted as scroll.
        }
        "color" => {
            if low == "currentcolor" || low == "inherit" {
                styles.color = inherited.color;
            } else if let Some(c) = parse_color(v) {
                styles.color = Some(c);
            }
        }
        "font-size" => {
            let scale = crate::platform::text_scale() as f32;
            let size = match low.as_str() {
                "xx-small" => Some(9.0),
                "x-small" => Some(10.0),
                "small" => Some(13.0),
                "medium" => Some(16.0),
                "large" => Some(18.0),
                "x-large" => Some(24.0),
                "xx-large" => Some(32.0),
                "xxx-large" => Some(48.0),
                "larger" => Some(inherited.font_size * 1.2),
                "smaller" => Some(inherited.font_size / 1.2),
                _ => eval(v, inherited.font_size, inherited.font_size, ctx),
            };
            if let Some(size) = size {
                // Declared sizes scale once; inherited arrive scaled.
                // em/% already relative to (scaled) parent, so only
                // scale absolute-ish values: px/pt/vw keywords.
                let relative = low.ends_with("em") || low.ends_with('%') || low == "larger" || low == "smaller";
                styles.font_size = if relative { size } else { size * scale };
                styles.font_size = styles.font_size.clamp(0.0, 2000.0);
            }
        }
        "font-weight" => {
            styles.font_weight = match low.as_str() {
                "bold" | "bolder" | "600" | "700" | "800" | "900" => FontWeight::Bold,
                _ => FontWeight::Normal,
            };
        }
        "font-style" => {
            styles.font_style_italic = low.starts_with("italic") || low.starts_with("oblique");
        }
        "font-family" => styles.font_family = String::from(v),
        "text-align" => styles.text_align = parse_text_align(v, styles.text_align),
        "line-height" => {
            if low == "normal" {
                styles.line_height_factor = None;
                styles.line_height_len = None;
            } else if let Ok(f) = v.parse::<f32>() {
                styles.line_height_factor = Some(f);
                styles.line_height_len = None;
            } else {
                styles.line_height_len = Some(String::from(v));
                styles.line_height_factor = None;
            }
        }
        "white-space" => {
            styles.white_space = match low.as_str() {
                "nowrap" => WhiteSpace::Nowrap,
                "pre" => WhiteSpace::Pre,
                "pre-wrap" | "break-spaces" => WhiteSpace::PreWrap,
                "pre-line" => WhiteSpace::PreLine,
                _ => WhiteSpace::Normal,
            };
        }
        "visibility" => {
            styles.visibility_hidden = low == "hidden" || low == "collapse";
            styles.visibility_collapse = low == "collapse";
            styles.visibility_collapse_specified = low == "collapse";
        }
        "opacity" => {
            if let Ok(o) = v.trim_end_matches('%').parse::<f32>() {
                let o = if v.ends_with('%') { o / 100.0 } else { o };
                styles.opacity = o.clamp(0.0, 1.0);
            }
        }
        "z-index" => {
            if low == "auto" {
                styles.z_auto = true;
                styles.z_index = 0;
            } else if let Ok(z) = v.parse::<i32>() {
                styles.z_auto = false;
                styles.z_index = z;
            }
        }
        "content" => styles.content = Some(String::from(v)),
        "counter-reset" => styles.counter_reset = Some(String::from(v)),
        "counter-increment" => styles.counter_increment = Some(String::from(v)),
        "counter-set" => styles.counter_set = Some(String::from(v)),
        "clip" => {
            styles.clip_rect = parse_clip_rect(v);
        }
        "overflow-x" => styles.overflow_x = parse_overflow(&low),
        "overflow-y" => styles.overflow_y = parse_overflow(&low),
        "flex-direction" => {
            styles.flex_direction = match low.as_str() {
                "row-reverse" => FlexDirection::RowReverse,
                "column" => FlexDirection::Column,
                "column-reverse" => FlexDirection::ColumnReverse,
                _ => FlexDirection::Row,
            };
        }
        "flex-wrap" => {
            // nowrap | wrap | wrap-reverse | balance, and the
            // two-value forms "wrap balance", "balance
            // wrap-reverse", ... Balance implies wrapping.
            let toks: Vec<&str> = low.split_whitespace().collect();
            if toks.iter().all(|t| matches!(*t, "nowrap" | "wrap" | "wrap-reverse" | "balance"))
                && !toks.is_empty()
            {
                styles.flex_wrap = toks.iter().any(|t| *t != "nowrap");
                styles.flex_wrap_reverse = toks.contains(&"wrap-reverse");
                styles.flex_wrap_balance = toks.contains(&"balance");
            }
        }
        "flex-line-count" => {
            styles.flex_line_count = if low == "auto" {
                None
            } else {
                low.parse::<usize>().ok().filter(|n| *n >= 1)
            };
        }
        "-webkit-box-orient" => {
            styles.flex_direction = if low.starts_with("vertical") {
                FlexDirection::Column
            } else {
                FlexDirection::Row
            };
        }
        "-webkit-box-direction" => {
            if low == "reverse" {
                styles.flex_direction = match styles.flex_direction {
                    FlexDirection::Row => FlexDirection::RowReverse,
                    FlexDirection::Column => FlexDirection::ColumnReverse,
                    other => other,
                };
            }
        }
        "-webkit-box-pack" => {
            styles.justify_content = match low.as_str() {
                "end" => Justify::FlexEnd,
                "center" => Justify::Center,
                "justify" => Justify::SpaceBetween,
                _ => Justify::FlexStart,
            };
        }
        "-webkit-box-align" => {
            styles.align_items = match low.as_str() {
                "start" => Align::FlexStart,
                "end" => Align::FlexEnd,
                "center" => Align::Center,
                "baseline" => Align::Baseline,
                _ => Align::Stretch,
            };
        }
        "-webkit-box-flex" => {
            if let Some(f) = parse_flex_factor(v) {
                if f >= 0.0 {
                    styles.flex_grow = f;
                }
            }
        }
        "writing-mode" => {
            styles.writing_mode = match low.as_str() {
                "vertical-rl" => WritingMode::VerticalRl,
                "vertical-lr" => WritingMode::VerticalLr,
                "sideways-rl" => WritingMode::SidewaysRl,
                "sideways-lr" => WritingMode::SidewaysLr,
                "tb-rl" => WritingMode::VerticalRl,
                "tb-lr" => WritingMode::VerticalLr,
                _ => WritingMode::HorizontalTb,
            };
        }
        "direction" => styles.direction_rtl = low == "rtl",
        "text-orientation" => {
            styles.text_orientation_upright = low == "upright";
            styles.text_orientation_sideways = low == "sideways";
        }
        // Multi-column.
        "column-count" => {
            styles.column_count = if low == "auto" {
                None
            } else {
                v.trim().parse::<u32>().ok().filter(|n| *n >= 1)
            };
        }
        "column-width" => styles.column_width = opt_len(v),
        "columns" => {
            // Shorthand also expanded in css.rs; handle here too
            // for inline styles that bypass expansion.
            styles.column_count = None;
            styles.column_width = None;
            for tok in css::split_value_tokens(v) {
                if let Ok(n) = tok.parse::<u32>() {
                    styles.column_count = Some(n.max(1));
                } else if tok.eq_ignore_ascii_case("auto") {
                } else {
                    styles.column_width = Some(tok);
                }
            }
        }
        "column-fill" => styles.column_fill_auto = low == "auto",
        "column-span" => styles.column_span_all = low == "all",
        "column-rule-width" => styles.column_rule_width = opt_len(v),
        "column-rule-style" => styles.column_rule_style = low.clone(),
        "column-rule-color" => {
            styles.column_rule_color = parse_color(v).or(styles.column_rule_color);
        }
        "column-rule" => {
            for tok in css::split_value_tokens(v) {
                let t = tok.to_ascii_lowercase();
                if matches!(t.as_str(),
                    "none" | "hidden" | "solid" | "dashed" | "dotted"
                    | "double" | "groove" | "ridge" | "inset" | "outset")
                {
                    styles.column_rule_style = t;
                } else if matches!(t.as_str(), "thin" | "medium" | "thick")
                    || css::parse_length_token(&tok).is_some()
                {
                    styles.column_rule_width = Some(tok);
                } else if let Some(c) = parse_color(&tok) {
                    styles.column_rule_color = Some(c);
                }
            }
        }
        "break-inside" | "page-break-inside" => {
            styles.break_inside_avoid =
                matches!(low.as_str(), "avoid" | "avoid-page" | "avoid-column");
        }
        "break-before" | "page-break-before" => {
            styles.break_before = low.clone();
        }
        "break-after" | "page-break-after" => {
            styles.break_after = low.clone();
        }
        "quotes" => {
            if low == "none" {
                styles.quotes = Vec::new();
                styles.quotes_none = true;
            } else if low == "auto" {
                styles.quotes = Vec::new();
                styles.quotes_none = false;
            } else {
                // Pairs of string literals.
                let mut strings: Vec<String> = Vec::new();
                let bytes = v.as_bytes();
                let mut i = 0usize;
                while i < bytes.len() {
                    if bytes[i] == b'"' || bytes[i] == b'\'' {
                        let quote = bytes[i];
                        i += 1;
                        let start = i;
                        while i < bytes.len() && bytes[i] != quote {
                            if bytes[i] == b'\\' {
                                i += 1;
                            }
                            i += 1;
                        }
                        strings.push(decode_css_string(
                            &v[start..i.min(v.len())],
                        ));
                    }
                    i += 1;
                }
                styles.quotes = strings
                    .chunks(2)
                    .filter(|c| c.len() == 2)
                    .map(|c| (c[0].clone(), c[1].clone()))
                    .collect();
                styles.quotes_none = false;
            }
        }
        "unicode-bidi" => {
            styles.bidi_override = low == "bidi-override";
        }
        "justify-content" | "justify-items" => {
            styles.justify_content = parse_justify(&low);
            styles.justify_content_safe = low.starts_with("safe ");
        }
        "align-items" => {
            styles.align_items = parse_align(&low);
            styles.align_items_safe = low.starts_with("safe ");
        }
        "align-self" => {
            styles.align_self = if low == "auto" { None } else { Some(parse_align(&low)) };
            styles.align_self_safe = low.starts_with("safe ");
        }
        "align-content" => {
            styles.align_content = parse_justify(&low);
            styles.align_content_safe = low.starts_with("safe ");
        }
        "row-gap" | "grid-row-gap" => styles.row_gap = opt_len(v),
        "column-gap" | "grid-column-gap" => styles.column_gap = opt_len(v),
        // gap shorthand: <row-gap> [<column-gap>]; calc() may
        // contain spaces, so split on top-level whitespace only.
        "gap" | "grid-gap" => {
            let parts = split_top_level_ws(v);
            if let Some(r) = parts.first() {
                styles.row_gap = opt_len(r);
                styles.column_gap = opt_len(parts.get(1).unwrap_or(r));
            }
        }
        "flex-grow" => {
            if let Some(f) = parse_flex_factor(v) {
                if f >= 0.0 {
                    styles.flex_grow = f;
                }
            }
        }
        "flex-shrink" => {
            if let Some(f) = parse_flex_factor(v) {
                if f >= 0.0 {
                    styles.flex_shrink = f;
                }
            }
        }
        "flex-basis" => {
            // Negative length/percentage basis is invalid.
            let t = v.trim();
            let negative = t.starts_with('-')
                && t[1..].chars().next().map(|c| c.is_ascii_digit() || c == '.').unwrap_or(false);
            if !negative {
                styles.flex_basis = opt_len(v);
            }
        }
        "order" => styles.order = v.parse().unwrap_or(0),
        "grid-template-columns" => styles.grid_template_columns = Some(String::from(v)),
        "grid-template-rows" => styles.grid_template_rows = Some(String::from(v)),
        "grid-auto-columns" => styles.grid_auto_columns = Some(String::from(v)),
        "grid-auto-rows" => styles.grid_auto_rows = Some(String::from(v)),
        "grid" | "grid-template" => {
            // <grid-template-rows> / <grid-template-columns>;
            // a lone track list is rows, columns none. Area
            // strings are not placed by this engine; a value
            // with quoted areas still yields its track sizes
            // after the strings on each side of the slash.
            let strip_areas = |side: &str| -> String {
                let mut out = String::new();
                let mut quote: Option<char> = None;
                for ch in side.chars() {
                    match quote {
                        Some(q) => { if ch == q { quote = None; } }
                        None if ch == '"' || ch == '\'' => quote = Some(ch),
                        None => out.push(ch),
                    }
                }
                String::from(out.trim())
            };
            if low == "none" {
                styles.grid_template_rows = None;
                styles.grid_template_columns = None;
            } else if let Some((rows, cols)) = v.split_once('/') {
                let rows = strip_areas(rows);
                let cols = strip_areas(cols);
                styles.grid_template_rows = if rows.is_empty() { None } else { Some(rows) };
                styles.grid_template_columns = if cols.is_empty() { None } else { Some(cols) };
            } else if !low.contains("auto-flow") && !low.contains("dense") {
                let rows = strip_areas(v);
                styles.grid_template_rows = if rows.is_empty() { None } else { Some(rows) };
                styles.grid_template_columns = None;
            }
        }
        "grid-column" | "grid-column-start" => styles.grid_column = Some(String::from(v)),
        "grid-row" | "grid-row-start" => styles.grid_row = Some(String::from(v)),
        "transform" => {
            // transform-origin is a separate property; applying
            // `transform` must not reset an origin already set by
            // the cascade (Clock hands set origin in the sheet and
            // rotate via inline style).
            let (ox, oy) = (styles.transform.origin_x, styles.transform.origin_y);
            styles.transform = parse_transform(v);
            styles.transform.origin_x = ox;
            styles.transform.origin_y = oy;
        }
        "rotate" => {
            if low != "none" {
                styles.transform.rotate = parse_angle(v);
            }
        }
        "text-decoration-line" | "text-decoration" => {
            styles.text_underline = low.contains("underline");
            styles.text_strike = low.contains("line-through");
        }
        "vertical-align" => {
            styles.vertical_align = match low.as_str() {
                "top" => VerticalAlign::Top,
                "middle" => VerticalAlign::Middle,
                "bottom" => VerticalAlign::Bottom,
                "sub" => VerticalAlign::Sub,
                "super" => VerticalAlign::Super,
                "text-top" => VerticalAlign::TextTop,
                "text-bottom" => VerticalAlign::TextBottom,
                _ => VerticalAlign::Baseline,
            };
            styles.vertical_align_len = if styles.vertical_align
                == VerticalAlign::Baseline
                && low != "baseline"
                && eval(v, 100.0, styles.font_size, ctx).is_some()
            {
                Some(String::from(v))
            } else {
                None
            };
        }
        "text-align-last" => {
            styles.text_align_last = match low.as_str() {
                "auto" | "initial" | "unset" => None,
                _ => Some(low.clone()),
            };
        }
        "text-indent" => {
            // <length>|<percentage> [hanging] [each-line]:
            // hanging/each-line are not modelled yet.
            for tok in low.split_whitespace() {
                if eval(tok, 100.0, styles.font_size, ctx).is_some() {
                    styles.text_indent = Some(String::from(tok));
                    break;
                }
            }
        }
        "float" => {
            // Logical floats resolve through writing-mode and
            // direction to a physical side (vertical modes:
            // block-start/end are the horizontal sides).
            let rtl = styles.direction_rtl;
            styles.float = match low.as_str() {
                "left" => Float::Left,
                "right" => Float::Right,
                "inline-start" => {
                    if styles.is_vertical() || !rtl {
                        Float::Left
                    } else {
                        Float::Right
                    }
                }
                "inline-end" => {
                    if styles.is_vertical() || !rtl {
                        Float::Right
                    } else {
                        Float::Left
                    }
                }
                "block-start" => match styles.writing_mode {
                    WritingMode::VerticalRl | WritingMode::SidewaysRl => {
                        Float::Right
                    }
                    _ => Float::Left,
                },
                "block-end" => match styles.writing_mode {
                    WritingMode::VerticalRl | WritingMode::SidewaysRl => {
                        Float::Left
                    }
                    _ => Float::Right,
                },
                _ => Float::None,
            };
        }
        "clear" => {
            styles.clear = match low.as_str() {
                "inline-start" => {
                    if styles.direction_rtl && !styles.is_vertical() {
                        String::from("right")
                    } else {
                        String::from("left")
                    }
                }
                "inline-end" => {
                    if styles.direction_rtl && !styles.is_vertical() {
                        String::from("left")
                    } else {
                        String::from("right")
                    }
                }
                "both" | "left" | "right" => low.clone(),
                _ => String::new(),
            };
        }
        "list-style-type" => {
            styles.list_style_none = low == "none";
            styles.list_style_type = low.clone();
        }
        "list-style-position" => {
            styles.list_style_inside = low == "inside";
        }
        "list-style-image" => {
            // Marker image: not painted (no fetch); a url()
            // suppresses the type marker in browsers only when
            // it loads, so keep the type marker.
        }
        "letter-spacing" => {
            styles.letter_spacing =
                if low == "normal" { 0.0 } else { eval(v, styles.font_size, styles.font_size, ctx).unwrap_or(0.0) };
        }
        "text-overflow" => styles.text_overflow_ellipsis = low == "ellipsis",
        "overflow-wrap" | "word-wrap" | "word-break" => {
            // Only break-all / anywhere create break
            // opportunities inside words (and shrink
            // min-content); overflow-wrap:break-word does not.
            styles.break_word = low == "anywhere"
                || (prop == "word-break" && low == "break-all");
        }
        "aspect-ratio" => {
            let v = v.trim().trim_start_matches("auto").trim().trim_start_matches("&&").trim();
            if let Some((a, b)) = v.split_once('/') {
                if let (Ok(a), Ok(b)) = (a.trim().parse::<f32>(), b.trim().parse::<f32>()) {
                    if b != 0.0 {
                        styles.aspect_ratio = Some(a / b);
                    }
                }
            } else if let Ok(r) = v.parse::<f32>() {
                styles.aspect_ratio = Some(r);
            }
        }
        "box-shadow" => styles.box_shadow = parse_shadow(v),
        "border-collapse" => styles.border_collapse = low == "collapse",
        "caption-side" => styles.caption_bottom = low == "bottom",
        "border-spacing" => {
            styles.border_spacing = eval(v, 0.0, styles.font_size, ctx).unwrap_or(0.0);
        }
        "object-fit" => styles.object_fit_cover = low == "cover",
        "table-layout" => styles.table_layout_fixed = low == "fixed",
        "transform-origin" => {
            // Keywords / percentages; lengths approximated as
            // fractions only when % (px origins are rare here).
            let mut ox: Option<f32> = None;
            let mut oy: Option<f32> = None;
            for tok in low.split_whitespace() {
                match tok {
                    "left" => ox = Some(0.0),
                    "right" => ox = Some(1.0),
                    "top" => oy = Some(0.0),
                    "bottom" => oy = Some(1.0),
                    "center" => {
                        if ox.is_none() { ox = Some(0.5); } else if oy.is_none() { oy = Some(0.5); }
                    }
                    _ => {
                        if let Some(pc) = tok.strip_suffix('%') {
                            if let Ok(v) = pc.parse::<f32>() {
                                if ox.is_none() { ox = Some(v / 100.0); }
                                else if oy.is_none() { oy = Some(v / 100.0); }
                            }
                        }
                    }
                }
            }
            styles.transform.origin_x = ox.unwrap_or(0.5);
            styles.transform.origin_y = oy.unwrap_or(0.5);
        }
        _ => {}
    }
}

/// Split on whitespace that is not inside parentheses (calc()).
fn split_top_level_ws(v: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    for (i, c) in v.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if c.is_whitespace() && depth == 0 => {
                if let Some(s) = start.take() {
                    parts.push(&v[s..i]);
                }
                continue;
            }
            _ => {}
        }
        if start.is_none() && !c.is_whitespace() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        parts.push(&v[s..]);
    }
    parts
}

fn parse_flex_factor(v: &str) -> Option<f32> {
    let low = v.trim().to_ascii_lowercase();
    match low.as_str() {
        "calc(infinity)" | "inf" | "infinity" => Some(f32::INFINITY),
        "calc(-infinity)" | "-inf" | "-infinity" => Some(f32::NEG_INFINITY),
        _ => low.parse::<f32>().ok(),
    }
}

fn opt_len(v: &str) -> Option<String> {
    let low = v.trim().to_ascii_lowercase();
    if matches!(low.as_str(), "auto" | "none" | "normal" | "inherit" | "initial" | "unset") {
        None
    } else {
        Some(String::from(v.trim()))
    }
}

fn parse_clip_rect(v: &str) -> Option<[Option<String>; 4]> {
    let low = v.trim().to_ascii_lowercase();
    let inner = low.strip_prefix("rect(")?.strip_suffix(')')?;
    let parts: Vec<&str> = inner
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    if parts.len() != 4 {
        return None;
    }
    let side = |t: &str| {
        if t == "auto" { None } else { Some(String::from(t)) }
    };
    Some([side(parts[0]), side(parts[1]), side(parts[2]), side(parts[3])])
}

fn parse_overflow(low: &str) -> Overflow {
    match low {
        "clip" => Overflow::Clip,
        "hidden" => Overflow::Hidden,
        "scroll" => Overflow::Scroll,
        "auto" => Overflow::Auto,
        _ => Overflow::Visible,
    }
}

fn parse_justify(low: &str) -> Justify {
    // Overflow alignment keywords (safe/unsafe) do not change
    // the alignment position itself here.
    let low = low
        .strip_prefix("safe ")
        .or_else(|| low.strip_prefix("unsafe "))
        .unwrap_or(low)
        .trim();
    match low {
        "flex-start" | "flow-start" => Justify::FlexStart,
        "flex-end" | "flow-end" => Justify::FlexEnd,
        "start" | "self-start" => Justify::Start,
        "end" | "self-end" => Justify::End,
        "left" => Justify::Left,
        "right" => Justify::Right,
        "center" => Justify::Center,
        "space-between" => Justify::SpaceBetween,
        "space-around" => Justify::SpaceAround,
        "space-evenly" => Justify::SpaceEvenly,
        "stretch" | "normal" => Justify::Stretch,
        _ => Justify::Start,
    }
}

fn parse_align(low: &str) -> Align {
    let low = low
        .strip_prefix("safe ")
        .or_else(|| low.strip_prefix("unsafe "))
        .unwrap_or(low)
        .trim();
    match low {
        "flex-start" | "flow-start" => Align::FlexStart,
        "flex-end" | "flow-end" => Align::FlexEnd,
        "start" => Align::Start,
        "end" => Align::End,
        "self-start" => Align::SelfStart,
        "self-end" => Align::SelfEnd,
        "center" => Align::Center,
        "baseline" | "first baseline" => Align::Baseline,
        "last baseline" => Align::LastBaseline,
        "left" => Align::Left,
        "right" => Align::Right,
        _ => Align::Stretch,
    }
}

fn parse_transform(v: &str) -> Transform {
    let mut t = Transform::identity();
    let low = v.to_ascii_lowercase();
    if low == "none" {
        return t;
    }
    // Scan function calls.
    let mut rest = v;
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim().rsplit(|c: char| c.is_whitespace()).next().unwrap_or("").to_ascii_lowercase();
        let Some(close) = rest[open..].find(')') else { break };
        let args = &rest[open + 1..open + close];
        let parts: Vec<String> = css::split_top_level(args, ',')
            .iter()
            .flat_map(|p| css::split_value_tokens(p))
            .collect();
        match name.as_str() {
            "translate" => {
                if !parts.is_empty() {
                    t.tx = Some(parts[0].clone());
                }
                if parts.len() > 1 {
                    t.ty = Some(parts[1].clone());
                }
            }
            "translatex" => t.tx = parts.first().cloned(),
            "translatey" => t.ty = parts.first().cloned(),
            "scale" => {
                if let Some(s) = parts.first().and_then(|p| p.parse::<f32>().ok()) {
                    t.sx = s;
                    t.sy = s;
                }
                if let Some(s) = parts.get(1).and_then(|p| p.parse::<f32>().ok()) {
                    t.sy = s;
                }
            }
            "scalex" => {
                if let Some(s) = parts.first().and_then(|p| p.parse::<f32>().ok()) {
                    t.sx = s;
                }
            }
            "scaley" => {
                if let Some(s) = parts.first().and_then(|p| p.parse::<f32>().ok()) {
                    t.sy = s;
                }
            }
            "rotate" => {
                if let Some(a) = parts.first() {
                    t.rotate = parse_angle(a);
                }
            }
            "matrix" => {
                // matrix(a,b,c,d,e,f): take scale + translate approx.
                let nums: Vec<f32> = parts.iter().filter_map(|p| p.parse().ok()).collect();
                if nums.len() == 6 {
                    t.sx = nums[0];
                    t.sy = nums[3];
                    t.tx = Some(alloc::format!("{}px", nums[4]));
                    t.ty = Some(alloc::format!("{}px", nums[5]));
                }
            }
            _ => {}
        }
        rest = &rest[open + close + 1..];
    }
    t
}

pub fn parse_angle(s: &str) -> f32 {
    let s = s.trim().to_ascii_lowercase();
    if let Some(v) = s.strip_suffix("deg") {
        v.parse().unwrap_or(0.0)
    } else if let Some(v) = s.strip_suffix("rad") {
        v.parse::<f32>().unwrap_or(0.0) * 57.29578
    } else if let Some(v) = s.strip_suffix("turn") {
        v.parse::<f32>().unwrap_or(0.0) * 360.0
    } else if let Some(v) = s.strip_suffix("grad") {
        v.parse::<f32>().unwrap_or(0.0) * 0.9
    } else {
        s.parse().unwrap_or(0.0)
    }
}

fn parse_shadow(v: &str) -> Option<Shadow> {
    if v.trim().eq_ignore_ascii_case("none") {
        return None;
    }
    let first = css::split_top_level(v, ',').into_iter().next()?;
    let mut lengths: Vec<f32> = Vec::new();
    let mut color = Color { r: 0, g: 0, b: 0, a: 128 };
    let mut inset = false;
    for tok in css::split_value_tokens(&first) {
        if tok.eq_ignore_ascii_case("inset") {
            inset = true;
        } else if let Some(c) = parse_color(&tok) {
            color = c;
        } else if let Some((n, _)) = css::parse_length_token(&tok) {
            lengths.push(n);
        }
    }
    if lengths.len() < 2 {
        return None;
    }
    Some(Shadow {
        dx: lengths[0],
        dy: lengths[1],
        blur: lengths.get(2).copied().unwrap_or(0.0),
        color,
        inset,
    })
}

// ---------------------------------------------------------------------
// Measurement
// ---------------------------------------------------------------------

/// Width of `text` at `font_size` in the proportional font: sum of
/// per-glyph advances scaled so one monospace cell
/// (`font_size * 0.6` px, 8 advance units) stays the reference.
/// The renderer uses exactly this sum.
pub fn measure_text_width(text: &str, font_size: f32) -> f32 {
    // Natural proportional advances from the AA atlas (Noto Sans);
    // fallback to the old 8x8-derived units for other glyphs.
    // Arabic shaped first: presentation-form advances (and
    // lam-alef merges) are what the renderer draws.
    let shaped = crate::drivers::vesa::bidi::shape_arabic(text);
    shaped.chars().map(|ch| {
        let atlas = crate::drivers::vesa::font_aa::aa_glyph(ch);
        if crate::drivers::vesa::ttf::use_vector(ch as u32, font_size, atlas.is_some()) {
            if let Some(a) = crate::drivers::vesa::ttf::embedded_advance(ch as u32, font_size) {
                return a;
            }
        }
        match atlas {
            Some(g) => g.adv4 as f32 / 4.0 * font_size / 32.0,
            None => crate::drivers::vesa::prop_advance(ch) as f32 * font_size * 0.6 / 8.0,
        }
    }).sum()
}

/// Does this font-family list resolve to a monospace font?
/// The engine has one proportional face, so a monospace
/// family is honoured by giving every glyph the '0' advance
/// (the ch unit), in layout and in the renderer alike.
pub fn is_monospace_family(font_family: &str) -> bool {
    font_family.split(',').next().map(|first| {
        let name = first.trim().trim_matches(|c| c == '"' || c == '\'')
            .to_ascii_lowercase();
        matches!(
            name.as_str(),
            "monospace" | "ui-monospace" | "courier" | "courier new"
                | "menlo" | "consolas" | "dejavu sans mono"
                | "liberation mono" | "noto sans mono" | "sf mono"
                | "roboto mono" | "source code pro" | "fira code"
                | "jetbrains mono" | "ibm plex mono"
        )
    }).unwrap_or(false)
}

/// Ahem, the CSS test font: every glyph advances exactly
/// 1em and paints as a solid em square (space blank), with
/// ascent 0.8em / descent 0.2em. Recognising it gives the
/// metrics the WPT reftests are written against when the
/// @font-face file itself is not loaded.
pub fn is_ahem_family(font_family: &str) -> bool {
    font_family.split(',').next().map(|first| {
        first.trim().trim_matches(|c| c == '"' || c == '\'')
            .eq_ignore_ascii_case("ahem")
    }).unwrap_or(false)
}

/// Font ascent as a fraction of font-size (Ahem 0.8em, the
/// stub font model 0.92em) and normal line-height factor.
fn font_ascent_factor(styles: &LayoutStyles) -> f32 {
    if is_ahem_family(&styles.font_family) { 0.8 } else { 0.92 }
}
fn font_normal_lh_factor(styles: &LayoutStyles) -> f32 {
    if is_ahem_family(&styles.font_family) { 1.0 } else { 1.2 }
}

fn text_width(b: &LayoutBox, text: &str) -> f32 {
    let base = if is_ahem_family(&b.styles.font_family) {
        text.chars().count() as f32 * b.styles.font_size
    } else if is_monospace_family(&b.styles.font_family) {
        let shaped = crate::drivers::vesa::bidi::shape_arabic(text);
        shaped.chars().count() as f32
            * measure_text_width("0", b.styles.font_size)
    } else {
        measure_text_width(text, b.styles.font_size)
    };
    base + b.styles.letter_spacing * text.chars().count() as f32
}

/// Resolve padding/border/margin edges against containing width.
fn resolve_edges(b: &mut LayoutBox, containing_width: f32, ctx: &Ctx) {
    let containing_width = b.pct_inline_basis.unwrap_or(containing_width);
    let fs = b.styles.font_size;
    let edge = |raw: &[String; 4], allow_auto: bool, b: &LayoutBox| -> (Edge, [bool; 4]) {
        let mut vals = [0.0f32; 4];
        let mut autos = [false; 4];
        for i in 0..4 {
            if allow_auto && raw[i].trim().eq_ignore_ascii_case("auto") {
                autos[i] = true;
            } else {
                vals[i] = eval(&raw[i], containing_width, fs, ctx).unwrap_or(0.0);
            }
        }
        let _ = b;
        (Edge { top: vals[0], right: vals[1], bottom: vals[2], left: vals[3] }, autos)
    };
    let (margin, autos) = edge(&b.styles.margin.clone(), true, b);
    b.margin = margin;
    b.margin_auto_left = autos[3];
    b.margin_auto_right = autos[1];
    b.margin_auto_top = autos[0];
    b.margin_auto_bottom = autos[2];
    b.padding = edge(&b.styles.padding.clone(), false, b).0;
    // Tables under the collapsing-borders model have no padding.
    if is_table_box(b) && b.styles.border_collapse {
        b.padding = Edge::new();
    }
    // Border widths count only when the style is not none/hidden
    // (an author `border: 1px solid` sets both; width alone with
    // no style paints nothing in CSS).
    let mut border = edge(&b.styles.border_width.clone(), false, b).0;
    let widths = [border.top, border.right, border.bottom, border.left];
    let mut out = [0.0f32; 4];
    for i in 0..4 {
        let style = &b.styles.border_style[i];
        out[i] = if style == "none" || style == "hidden" {
            0.0
        } else if style.is_empty() && widths[i] > 0.0 {
            // Width set without style (e.g. table border attr path):
            // keep it — several UA defaults rely on this.
            widths[i]
        } else {
            widths[i]
        };
    }
    border = Edge { top: out[0], right: out[1], bottom: out[2], left: out[3] };
    // A collapsed-border table's own border is a candidate on
    // the outer grid edges, not a box border around the grid:
    // the table width already includes the outer half-borders.
    if is_table_box(b) && b.styles.border_collapse {
        border = Edge::new();
    }
    b.border = border;
    if b.padding.left < 0.0 { b.padding.left = 0.0; }
    if b.padding.right < 0.0 { b.padding.right = 0.0; }
    if b.padding.top < 0.0 { b.padding.top = 0.0; }
    if b.padding.bottom < 0.0 { b.padding.bottom = 0.0; }
}

fn extras_w(b: &LayoutBox) -> f32 {
    b.padding.horizontal() + b.border.horizontal()
}
fn extras_h(b: &LayoutBox) -> f32 {
    b.padding.vertical() + b.border.vertical()
}

/// Specified width as border-box width, if resolvable.
fn specified_width(b: &LayoutBox, containing_width: f32, ctx: &Ctx) -> Option<f32> {
    if b.styles.width.is_none() && b.tag == "svg" {
        // Percentage width attribute resolves against the
        // containing block (it is not an intrinsic dimension).
        if let Some(attr) = b.attr("width").filter(|w| w.trim().ends_with('%')) {
            let v = eval(attr, containing_width, b.styles.font_size, ctx)?;
            return Some(v + extras_w(b));
        }
        return None;
    }
    let raw = b.styles.width.as_ref()?;
    let v = eval(raw, containing_width, b.styles.font_size, ctx)?;
    Some(if b.styles.box_sizing_border { v } else { v + extras_w(b) })
}
fn specified_height(b: &LayoutBox, containing: &Dimensions, ctx: &Ctx) -> Option<f32> {
    if b.styles.height.is_none() && b.tag == "svg" {
        if let Some(attr) = b.attr("height").filter(|h| h.trim().ends_with('%')) {
            if containing.pct_max_only {
                return None;
            }
            let basis = containing.height?;
            let v = eval(attr, basis, b.styles.font_size, ctx)?;
            return Some(v + extras_h(b));
        }
        return None;
    }
    let raw = b.styles.height.as_ref()?;
    if raw.contains('%') && (containing.height.is_none() || containing.pct_max_only) {
        return None;
    }
    let v = eval(raw, containing.height.unwrap_or(0.0), b.styles.font_size, ctx)?;
    Some(if b.styles.box_sizing_border { v } else { v + extras_h(b) })
}


/// Intrinsic sizing keyword in a width/height/min/max value:
/// max-content, min-content, fit-content, fit-content(<limit>).
#[derive(Debug, Clone, PartialEq)]
enum SizingKw {
    MaxContent,
    MinContent,
    FitContent(Option<String>),
    Stretch(Option<String>),
}

fn sizing_keyword(raw: &str) -> Option<SizingKw> {
    let low = raw.trim().to_ascii_lowercase();
    match low.as_str() {
        "max-content" => Some(SizingKw::MaxContent),
        "min-content" => Some(SizingKw::MinContent),
        "fit-content" => Some(SizingKw::FitContent(None)),
        "stretch" => Some(SizingKw::Stretch(None)),
        _ => {
            if let Some(inner) = low.strip_prefix("fit-content(").and_then(|t| t.strip_suffix(')')) {
                return Some(SizingKw::FitContent(Some(String::from(inner.trim()))));
            }
            let inner = low.strip_prefix("stretch(")?.strip_suffix(')')?;
            Some(SizingKw::Stretch(Some(String::from(inner.trim()))))
        }
    }
}

/// Intrinsic width of a decoded image under default sizing:
/// the intrinsic dimension if present, else derived through
/// the ratio from the intrinsic height, else the 300px default
/// object width (ratio-only images fit 300x150; layout clamps
/// to the containing block afterwards).
fn img_intrinsic_width(img: &crate::browser::image::Image) -> f32 {
    if let Some(w) = img.intrinsic_width {
        return w;
    }
    if let (Some(h), Some(r)) = (img.intrinsic_height, img.intrinsic_ratio) {
        return h * r;
    }
    if let Some(r) = img.intrinsic_ratio {
        // Ratio only: fit into the 300x150 default object size.
        return if 300.0 / r <= 150.0 { 300.0 } else { 150.0 * r };
    }
    if img.intrinsic_height.is_some() {
        return 300.0;
    }
    img.width as f32
}

fn img_intrinsic_height(img: &crate::browser::image::Image) -> f32 {
    if let Some(h) = img.intrinsic_height {
        return h;
    }
    if let (Some(w), Some(r)) = (img.intrinsic_width, img.intrinsic_ratio) {
        return w / r;
    }
    if let Some(r) = img.intrinsic_ratio {
        return if 300.0 / r <= 150.0 { 300.0 / r } else { 150.0 };
    }
    if img.intrinsic_width.is_some() {
        return 150.0;
    }
    img.height as f32
}

/// Preferred aspect ratio (width/height): explicit aspect-ratio,
/// else the intrinsic ratio of a replaced element.
fn intrinsic_ratio(b: &LayoutBox, ctx: &Ctx) -> Option<f32> {
    if let Some(r) = b.styles.aspect_ratio {
        if r > 0.0 {
            return Some(r);
        }
    }
    match b.tag.as_str() {
        "img" => {
            if let Some(img) = &b.image {
                if let Some(r) = img.intrinsic_ratio {
                    return Some(r);
                }
                if img.intrinsic_width.is_none()
                    && img.intrinsic_height.is_none()
                    && img.width > 0 && img.height > 0
                {
                    return Some(img.width as f32 / img.height as f32);
                }
                if img.intrinsic_width.is_some()
                    || img.intrinsic_height.is_some()
                {
                    // One intrinsic dimension, no ratio.
                    return None;
                }
            }
            let w = b.attr("width").and_then(|v| v.trim_end_matches("px").parse::<f32>().ok());
            let h = b.attr("height").and_then(|v| v.trim_end_matches("px").parse::<f32>().ok());
            match (w, h) {
                (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some(w / h),
                _ => None,
            }
        }
        "canvas" | "video" => {
            // Decoded video frame dimensions win over the
            // width/height attributes (intrinsic size).
            if b.tag == "video" {
                if let Some(img) = &b.image {
                    if img.width > 0 && img.height > 0 {
                        return Some(img.width as f32 / img.height as f32);
                    }
                }
            }
            let w = b.attr("width").and_then(|v| v.parse::<f32>().ok()).unwrap_or(300.0);
            let h = b.attr("height").and_then(|v| v.parse::<f32>().ok()).unwrap_or(150.0);
            if w > 0.0 && h > 0.0 { Some(w / h) } else { None }
        }
        "svg" => {
            // An <svg> with no viewBox and no width/height
            // attributes has no intrinsic ratio: the 300x150
            // default object size is a used size, not a ratio
            // to transfer through (percentage-sized svg in an
            // aspect-ratio box).
            let viewbox = b.attr("viewBox").or_else(|| b.attr("viewbox"));
            if let Some(vb) = viewbox {
                let nums: Vec<f32> = vb
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .filter(|p| !p.is_empty())
                    .filter_map(|p| p.parse().ok())
                    .collect();
                if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
                    return Some(nums[2] / nums[3]);
                }
            }
            let w = b.attr("width").filter(|v| !v.trim().ends_with('%'))
                .and_then(|v| eval(v, ctx.vw, b.styles.font_size, ctx));
            let h = b.attr("height").filter(|v| !v.trim().ends_with('%'))
                .and_then(|v| eval(v, ctx.vh, b.styles.font_size, ctx));
            match (w, h) {
                (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some(w / h),
                _ => None,
            }
        }
        // Replaced content image (content: url(...) on an
        // element or pseudo-element).
        _ => b.image.as_ref().and_then(|img| {
            img.intrinsic_ratio.or_else(|| {
                if img.width > 0 && img.height > 0 {
                    Some(img.width as f32 / img.height as f32)
                } else {
                    None
                }
            })
        }),
    }
}

fn border_estimate(b: &LayoutBox, sides: [usize; 2], ctx: &Ctx) -> f32 {
    sides
        .iter()
        .map(|&side| {
            if matches!(b.styles.border_style[side].as_str(), "none" | "hidden") {
                0.0
            } else {
                eval(&b.styles.border_width[side], 0.0, b.styles.font_size, ctx)
                    .unwrap_or(0.0)
            }
        })
        .sum::<f32>()
        .max(0.0)
}
fn extras_estimate_w(b: &LayoutBox, ctx: &Ctx) -> f32 {
    if is_table_box(b) && b.styles.border_collapse {
        return 0.0;
    }
    // Tables under the collapsing-borders model have no padding.
    let pad = if is_table_box(b) && b.styles.border_collapse {
        0.0
    } else {
        edge_estimate(&b.styles.padding, b, ctx)
    };
    pad + border_estimate(b, [3, 1], ctx)
}
fn extras_estimate_h(b: &LayoutBox, ctx: &Ctx) -> f32 {
    if is_table_box(b) && b.styles.border_collapse {
        return 0.0;
    }
    let pad = if b.tag == "table" && b.styles.border_collapse {
        0.0
    } else {
        edge_estimate_v(&b.styles.padding, b, ctx)
    };
    pad + border_estimate(b, [0, 2], ctx)
}

/// Padding/border extras with percentage padding resolved
/// against `basis` (the containing block inline size).
fn extras_estimate_w_basis(b: &LayoutBox, basis: f32, ctx: &Ctx) -> f32 {
    let basis = b.pct_inline_basis.unwrap_or(basis);
    let pad = if b.tag == "table" && b.styles.border_collapse {
        0.0
    } else {
        let l = eval(&b.styles.padding[3], basis, b.styles.font_size, ctx).unwrap_or(0.0);
        let r = eval(&b.styles.padding[1], basis, b.styles.font_size, ctx).unwrap_or(0.0);
        (l.max(0.0) + r.max(0.0))
    };
    pad + border_estimate(b, [3, 1], ctx)
}
fn extras_estimate_h_basis(b: &LayoutBox, basis: f32, ctx: &Ctx) -> f32 {
    let basis = b.pct_inline_basis.unwrap_or(basis);
    let pad = if b.tag == "table" && b.styles.border_collapse {
        0.0
    } else {
        let t = eval(&b.styles.padding[0], basis, b.styles.font_size, ctx).unwrap_or(0.0);
        let bot = eval(&b.styles.padding[2], basis, b.styles.font_size, ctx).unwrap_or(0.0);
        (t.max(0.0) + bot.max(0.0))
    };
    pad + border_estimate(b, [0, 2], ctx)
}
fn margin_estimate_basis(b: &LayoutBox, basis: f32, ctx: &Ctx) -> f32 {
    let basis = b.pct_inline_basis.unwrap_or(basis);
    let l = eval(&b.styles.margin[3], basis, b.styles.font_size, ctx).unwrap_or(0.0);
    let r = eval(&b.styles.margin[1], basis, b.styles.font_size, ctx).unwrap_or(0.0);
    l + r
}
fn margin_estimate_v_basis(b: &LayoutBox, basis: f32, ctx: &Ctx) -> f32 {
    let basis = b.pct_inline_basis.unwrap_or(basis);
    let t = eval(&b.styles.margin[0], basis, b.styles.font_size, ctx).unwrap_or(0.0);
    let bot = eval(&b.styles.margin[2], basis, b.styles.font_size, ctx).unwrap_or(0.0);
    t + bot
}

/// An <object> with no data attribute represents no
/// external resource: its fallback content is rendered and
/// the element is an ordinary inline box, not a replaced
/// 300x150 box (HTML object element).
fn object_fallback(b: &LayoutBox) -> bool {
    b.tag == "object"
        && b.attr("data").map(|d| d.trim().is_empty()).unwrap_or(true)
}

fn is_replaced(b: &LayoutBox) -> bool {
    b.image.is_some() || b.svg.is_some() || b.control.is_some()
        || matches!(b.tag.as_str(), "img" | "canvas" | "video" | "iframe" | "embed" | "object" | "input" | "svg")
            && !object_fallback(b)
}

/// Replaced box with an intrinsic ratio but no intrinsic
/// width or height (SVG viewBox only, SVG image ratio only):
/// its flex base size stretches into the available space.
fn ratio_only_replaced(b: &LayoutBox, ctx: &Ctx) -> bool {
    if intrinsic_ratio(b, ctx).is_none() {
        return false;
    }
    match b.tag.as_str() {
        "svg" => {
            let w = b.attr("width").map(|v| !v.trim().ends_with('%')).unwrap_or(false);
            let h = b.attr("height").map(|v| !v.trim().ends_with('%')).unwrap_or(false);
            !w && !h
        }
        "img" => b.image.as_ref().map(|img| {
            img.intrinsic_ratio.is_some()
                && img.intrinsic_width.is_none()
                && img.intrinsic_height.is_none()
        }).unwrap_or(false),
        _ => false,
    }
}

/// Definite min/max size value (border-box) for one axis,
/// resolving percentages only against a definite basis.
/// Intrinsic keywords return None here (callers handle them).
fn definite_minmax_value(
    raw: &Option<String>,
    basis: Option<f32>,
    extras: f32,
    box_sizing_border: bool,
    b: &LayoutBox,
    ctx: &Ctx,
) -> Option<f32> {
    let raw = raw.as_ref()?;
    if sizing_keyword(raw).is_some() {
        return None;
    }
    if raw.contains('%') && basis.is_none() {
        return None;
    }
    let v = eval(raw, basis.unwrap_or(0.0), b.styles.font_size, ctx)?;
    Some(if box_sizing_border { v } else { v + extras })
}

/// Specified border-box height when it is a definite length
/// (percentage resolves only against a definite basis).
fn definite_height_value(b: &LayoutBox, basis: Option<f32>, ctx: &Ctx) -> Option<f32> {
    let raw = b.styles.height.as_ref()?;
    if sizing_keyword(raw).is_some() {
        return None;
    }
    if raw.contains('%') && basis.is_none() {
        return None;
    }
    let v = eval(raw, basis.unwrap_or(0.0), b.styles.font_size, ctx)?;
    Some(if b.styles.box_sizing_border { v } else { v + extras_estimate_h(b, ctx) })
}
/// Definite height with percentage padding resolved against
/// the containing block's inline size (`inline_basis`), which
/// is not the height basis.
fn definite_height_value_inline(
    b: &LayoutBox,
    basis: Option<f32>,
    inline_basis: f32,
    ctx: &Ctx,
) -> Option<f32> {
    let raw = b.styles.height.as_ref()?;
    if sizing_keyword(raw).is_some() {
        return None;
    }
    if raw.contains('%') && basis.is_none() {
        return None;
    }
    let v = eval(raw, basis.unwrap_or(0.0), b.styles.font_size, ctx)?;
    Some(if b.styles.box_sizing_border {
        v
    } else {
        v + extras_estimate_h_basis(b, inline_basis, ctx)
    })
}
fn definite_width_value(b: &LayoutBox, basis: Option<f32>, ctx: &Ctx) -> Option<f32> {
    let raw = b.styles.width.as_ref()?;
    if sizing_keyword(raw).is_some() {
        return None;
    }
    if raw.contains('%') && basis.is_none() {
        return None;
    }
    let v = eval(raw, basis.unwrap_or(0.0), b.styles.font_size, ctx)?;
    // Percentage padding resolves against the containing
    // block's inline size (the width basis), on both axes.
    Some(if b.styles.box_sizing_border {
        v
    } else {
        v + extras_estimate_w_basis(b, basis.unwrap_or(0.0), ctx)
    })
}

/// Border-box width transferred through the aspect ratio from a
/// definite border-box height.
fn width_from_height(b: &LayoutBox, border_h: f32, ctx: &Ctx) -> Option<f32> {
    let ratio = intrinsic_ratio(b, ctx)?;
    if b.styles.box_sizing_border {
        // The preferred ratio applies to the border box.
        return Some((border_h * ratio).max(extras_estimate_w(b, ctx)));
    }
    let content_h = (border_h - extras_estimate_h(b, ctx)).max(0.0);
    Some(content_h * ratio + extras_estimate_w(b, ctx))
}
fn height_from_width(b: &LayoutBox, border_w: f32, ctx: &Ctx) -> Option<f32> {
    let ratio = intrinsic_ratio(b, ctx)?;
    if b.styles.box_sizing_border {
        return Some((border_w / ratio).max(extras_estimate_h(b, ctx)));
    }
    let content_w = (border_w - extras_estimate_w(b, ctx)).max(0.0);
    Some(content_w / ratio + extras_estimate_h(b, ctx))
}

fn has_intrinsic_content(b: &LayoutBox) -> bool {
    b.text.is_some() || !b.children.is_empty() || b.image.is_some()
        || b.control.is_some() || b.svg.is_some()
        || matches!(b.tag.as_str(), "img" | "canvas" | "video" | "iframe" | "embed" | "object" | "input")
}

fn clamp_width(b: &LayoutBox, mut w: f32, containing_width: f32, ctx: &Ctx) -> f32 {
    // Min/max-width apply to the content box; the scrollbar
    // gutter folded into padding is inside that size.
    let conv = |v: f32| {
        if b.styles.box_sizing_border {
            v
        } else {
            v + extras_w(b) - b.gutter[1] - b.gutter[3]
        }
    };
    // Intrinsic keyword limits resolve against the content; a
    // contentless probe box (clamp_main) only carries its extras.
    let kw_width = |raw: &str| -> Option<f32> {
        match sizing_keyword(raw)? {
            SizingKw::MaxContent => {
                Some(if has_intrinsic_content(b) { natural_width(b, ctx) } else { extras_w(b) })
            }
            SizingKw::FitContent(limit) => {
                if !has_intrinsic_content(b) {
                    return Some(extras_w(b));
                }
                let max_c = natural_width(b, ctx);
                let min_c = min_content_width_raw(b, None, None, ctx);
                let avail = match &limit {
                    Some(l) => eval(l, containing_width, b.styles.font_size, ctx)
                        .map(|v| v - b.margin.horizontal())
                        .unwrap_or(containing_width),
                    None => containing_width - b.margin.horizontal(),
                };
                Some(max_c.min(min_c.max(avail)))
            }
            SizingKw::Stretch(limit) => {
                let avail = match &limit {
                    Some(l) => eval(l, containing_width, b.styles.font_size, ctx)
                        .unwrap_or(containing_width),
                    None => containing_width,
                };
                Some((avail - b.margin.horizontal()).max(0.0))
            }
            SizingKw::MinContent => {
                Some(if has_intrinsic_content(b) { min_content_width_raw(b, None, None, ctx) } else { extras_w(b) })
            }
        }
    };
    if let Some(max) = &b.styles.max_width {
        if let Some(v) = kw_width(max) {
            w = w.min(v);
        } else if let Some(v) = eval(max, containing_width, b.styles.font_size, ctx) {
            w = w.min(conv(v));
        }
    }
    if let Some(min) = &b.styles.min_width {
        if let Some(v) = kw_width(min) {
            w = w.max(v);
        } else if let Some(v) = eval(min, containing_width, b.styles.font_size, ctx) {
            w = w.max(conv(v));
        }
    }
    w.max(0.0)
}
fn clamp_height(b: &LayoutBox, mut h: f32, containing: &Dimensions, ctx: &Ctx) -> f32 {
    let conv = |v: f32| {
        if b.styles.box_sizing_border {
            v
        } else {
            v + extras_h(b) - b.gutter[0] - b.gutter[2]
        }
    };
    let kw_height = |raw: &str| -> Option<f32> {
        if sizing_keyword(raw).is_some() && is_replaced(b) && b.content_width > 0.0 {
            if let Some(h) = height_from_width(b, b.content_width + extras_w(b), ctx) {
                return Some(h);
            }
        }
        match sizing_keyword(raw)? {
            SizingKw::MaxContent | SizingKw::FitContent(_) | SizingKw::Stretch(_) => Some(
                if has_intrinsic_content(b) {
                    // Block-axis intrinsic sizes are the content
                    // height at the used width (not at the
                    // min-content width).
                    let w = if b.content_width > 0.0 {
                        b.content_width + extras_w(b)
                    } else {
                        natural_width(b, ctx)
                    };
                    natural_height(b, w, ctx)
                } else {
                    extras_h(b)
                },
            ),
            SizingKw::MinContent => Some(
                if has_intrinsic_content(b) {
                    let w = if b.content_width > 0.0 {
                        b.content_width + extras_w(b)
                    } else {
                        natural_width(b, ctx)
                    };
                    natural_height(b, w, ctx)
                } else {
                    extras_h(b)
                },
            ),
        }
    };
    if let Some(max) = &b.styles.max_height {
        if let Some(v) = kw_height(max) {
            h = h.min(v);
        } else if !(max.contains('%') && containing.height.is_none()) {
            if let Some(v) = eval(max, containing.height.unwrap_or(0.0), b.styles.font_size, ctx) {
                h = h.min(conv(v));
            }
        }
    }
    if let Some(min) = &b.styles.min_height {
        if let Some(v) = kw_height(min) {
            h = h.max(v);
        } else if !(min.contains('%') && (containing.height.is_none() || containing.pct_max_only)) {
            if let Some(v) = eval(min, containing.height.unwrap_or(0.0), b.styles.font_size, ctx) {
                h = h.max(conv(v));
            }
        }
    }
    h.max(0.0)
}

/// Natural (max-content) border-box width, margins excluded.
fn is_css_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}')
}

fn is_whitespace_text(b: &LayoutBox) -> bool {
    b.text.as_deref()
        .map(|t| t.chars().all(is_css_space))
        .unwrap_or(false)
}

/// Boxes that do not break the current line between an inline
/// run and a following float/abspos/continuation: display:none,
/// out-of-flow and floated boxes, and collapsible whitespace
/// (a whitespace-only run after an abspos box must not detach
/// a following float from its line: between-float-and-text,
/// where it anchored the float below the line instead of at
/// its top). Preformatted whitespace is content, not
/// transparent.
fn line_transparent(c: &LayoutBox) -> bool {
    c.box_type == BoxType::None
        || c.is_out_of_flow()
        || c.styles.float != Float::None
        || (is_whitespace_text(c)
            && !matches!(
                c.styles.white_space,
                WhiteSpace::Pre | WhiteSpace::PreWrap
            ))
}

/// Concatenated text of a box subtree (for atom bidi class).
fn box_text(b: &LayoutBox) -> String {
    let mut out = String::new();
    if let Some(t) = &b.text {
        out.push_str(t);
    }
    for child in &b.children {
        out.push_str(&box_text(child));
    }
    out
}

/// Clamp a forced (stretch) border-box height by definite
/// min/max-height, for intrinsic sizing contributions.
fn clamp_forced_height(b: &LayoutBox, mut h: f32, ctx: &Ctx) -> f32 {
    let conv = |v: f32| {
        if b.styles.box_sizing_border {
            v
        } else {
            v + extras_estimate_h(b, ctx)
        }
    };
    if let Some(max) = &b.styles.max_height {
        if sizing_keyword(max).is_none() && !max.contains('%') {
            if let Some(v) = eval(max, 0.0, b.styles.font_size, ctx) {
                h = h.min(conv(v));
            }
        }
    }
    if let Some(min) = &b.styles.min_height {
        if sizing_keyword(min).is_none() && !min.contains('%') {
            if let Some(v) = eval(min, 0.0, b.styles.font_size, ctx) {
                h = h.max(conv(v));
            }
        }
    }
    h.max(0.0)
}

/// Classic scrollbar thickness reserved for a scroll
/// container (0 for non-scrollers, tables, inline boxes and
/// replaced boxes, where overflow does not create one).
pub fn scrollbar_thickness(b: &LayoutBox) -> (f32, f32) {
    if is_table_box(b)
        || b.box_type == BoxType::Inline
        || b.image.is_some()
        || b.control.is_some()
        || b.svg.is_some()
        || b.text.is_some()
    {
        return (0.0, 0.0);
    }
    let (ox, oy) = computed_overflow(b);
    (
        if ox == Overflow::Scroll { 10.0 } else { 0.0 },
        if oy == Overflow::Scroll { 10.0 } else { 0.0 },
    )
}

fn natural_width(b: &LayoutBox, ctx: &Ctx) -> f32 {
    natural_width_hb(b, None, None, ctx)
}

/// Max-content width with a definite containing height basis
/// (for percentage heights) and/or a forced definite border-box
/// height (flex stretch), so aspect-ratio transfer and
/// percentage-height descendants contribute correctly.
fn natural_width_hb(
    b: &LayoutBox,
    height_basis: Option<f32>,
    forced_h: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    natural_width_hb_inner(b, height_basis, forced_h, false, false, ctx)
}

/// Max-content width without the box's own min/max-width
/// clamp (flex base size: hypothetical size applies the clamp,
/// distribution starts from the unclamped base).
fn natural_width_hb_raw(
    b: &LayoutBox,
    height_basis: Option<f32>,
    forced_h: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    natural_width_hb_inner(b, height_basis, forced_h, true, false, ctx)
}

/// Max-content width of the content alone, ignoring the
/// box's own width and min/max-width (flex-basis: content).
fn natural_width_content_raw(
    b: &LayoutBox,
    height_basis: Option<f32>,
    forced_h: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    natural_width_hb_inner(b, height_basis, forced_h, true, true, ctx)
}

fn natural_width_hb_inner(
    b: &LayoutBox,
    height_basis: Option<f32>,
    forced_h: Option<f32>,
    raw: bool,
    ignore_width: bool,
    ctx: &Ctx,
) -> f32 {
    if !ignore_width {
    if let Some(raw) = &b.styles.width {
        match sizing_keyword(raw) {
            Some(SizingKw::MinContent) => return min_content_width_hb(b, height_basis, forced_h, ctx),
            Some(_) => {}
            None => {
                if let Some(w) = definite_width_value(b, None, ctx) {
                    // Percentage padding resolves against the
                    // containing inline size: in a vertical
                    // writing mode the height basis is that
                    // size (stretched vertical flex item).
                    let w = if b.styles.is_vertical() {
                        match height_basis {
                            Some(hb) => w - extras_estimate_w(b, ctx)
                                + extras_estimate_w_basis(b, hb, ctx),
                            None => w,
                        }
                    } else {
                        w
                    };
                    return w.max(0.0);
                }
            }
        }
    }
    }
    let own_def_h = forced_h
        .map(|h| clamp_forced_height(b, h, ctx))
        .or_else(|| definite_height_value(b, height_basis, ctx));
    if let Some(h) = own_def_h {
        if ignore_width || b.styles.width.is_none() || b.styles.width.as_ref().map(|w| sizing_keyword(w).is_some()).unwrap_or(false) {
            if let Some(w) = width_from_height(b, h, ctx) {
                // Transferred size, floored by min-content for
                // non-replaced boxes whose content cannot shrink.
                let floor = if b.text.is_none() && !b.children.is_empty() {
                    min_content_width_raw(b, height_basis, forced_h, ctx)
                } else {
                    0.0
                };
                return if raw { w.max(floor) } else { clamp_intrinsic_width(b, w.max(floor), ctx) };
            }
        }
    }
    let content = natural_content_width_hb(b, height_basis, forced_h, ctx);
    // A classic vertical scrollbar gutter adds to the
    // content-based intrinsic width (the content keeps its
    // size and the bar sits beside it); a definite width
    // above already includes the gutter inside it.
    let mut w = (content + extras_estimate_w(b, ctx) + scrollbar_thickness(b).1).max(0.0);
    // Aspect-ratio box with auto width and auto (or indefinite
    // percentage) height: the max-content width is floored by
    // the ratio applied to its content height, not just by
    // the content width (height:100% aspect-ratio:2 box with
    // one line of text is 2x as wide as it is tall).
    if b.styles.aspect_ratio.is_some()
        && !is_replaced(b)
        && (ignore_width
            || b.styles.width.is_none()
            || b.styles.width.as_ref().map(|x| sizing_keyword(x).is_some()).unwrap_or(false))
        && (b.styles.height.is_none()
            || b.styles.height.as_ref().map(|x| {
                sizing_keyword(x).is_some()
                    || (x.contains('%') && height_basis.is_none() && forced_h.is_none())
            }).unwrap_or(false))
    {
        let content_h = natural_height_raw(b, w, ctx);
        if let Some(w2) = width_from_height(b, content_h, ctx) {
            w = w.max(w2);
        }
    }
    // Transferred size through the ratio from a definite
    // min/max-height constraint (height itself auto).
    if intrinsic_ratio(b, ctx).is_some()
        && (ignore_width
            || b.styles.width.is_none()
            || b.styles.width.as_ref().map(|x| sizing_keyword(x).is_some()).unwrap_or(false))
        && (b.styles.height.is_none()
            || b.styles.height.as_ref().map(|x| sizing_keyword(x).is_some()).unwrap_or(false))
    {
        if let Some(h) = height_from_width(b, w, ctx) {
            let mut clamped = h;
            if let Some(max_h) = definite_minmax_value(
                &b.styles.max_height, height_basis,
                extras_estimate_h(b, ctx), b.styles.box_sizing_border, b, ctx,
            ) {
                clamped = clamped.min(max_h);
            }
            if let Some(min_h) = definite_minmax_value(
                &b.styles.min_height, height_basis,
                extras_estimate_h(b, ctx), b.styles.box_sizing_border, b, ctx,
            ) {
                clamped = clamped.max(min_h);
            }
            if (clamped - h).abs() > 0.01 {
                if let Some(w2) = width_from_height(b, clamped, ctx) {
                    w = if is_replaced(b) {
                        w2
                    } else {
                        // Non-replaced content cannot shrink
                        // below its min-content size.
                        w2.max(min_content_width_raw(b, height_basis, forced_h, ctx))
                    };
                }
            }
        }
    }
    if raw {
        w
    } else {
        clamp_intrinsic_width(b, w, ctx)
    }
}

/// Apply definite-length min/max-width to an intrinsic width.
fn clamp_intrinsic_width(b: &LayoutBox, mut w: f32, ctx: &Ctx) -> f32 {
    let conv = |v: f32| if b.styles.box_sizing_border { v } else { v + extras_estimate_w(b, ctx) };
    let kw_val = |raw: &str| -> Option<f32> {
        match sizing_keyword(raw)? {
            SizingKw::MaxContent | SizingKw::FitContent(_) => Some(
                natural_content_width_hb(b, None, None, ctx) + extras_estimate_w(b, ctx),
            ),
            SizingKw::MinContent => Some(
                min_content_content_width(b, None, None, ctx) + extras_estimate_w(b, ctx),
            ),
            SizingKw::Stretch(_) => None,
        }
    };
    // Max first, then min: min-width wins over max-width.
    if let Some(max) = &b.styles.max_width {
        if let Some(v) = kw_val(max) {
            w = w.min(v);
        } else if sizing_keyword(max).is_none() && !max.contains('%') {
            if let Some(v) = eval(max, 0.0, b.styles.font_size, ctx) {
                w = w.min(conv(v));
            }
        }
    }
    if let Some(min) = &b.styles.min_width {
        if let Some(v) = kw_val(min) {
            w = w.max(v);
        } else if sizing_keyword(min).is_none() && !min.contains('%') {
            if let Some(v) = eval(min, 0.0, b.styles.font_size, ctx) {
                w = w.max(conv(v));
            }
        }
    }
    w.max(0.0)
}

/// Min-content border-box width, margins excluded.
fn min_content_width(b: &LayoutBox, ctx: &Ctx) -> f32 {
    min_content_width_hb(b, None, None, ctx)
}

fn min_content_width_hb(
    b: &LayoutBox,
    height_basis: Option<f32>,
    forced_h: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    min_content_width_inner(b, height_basis, forced_h, false, ctx)
}

/// Raw min-content size of the content, ignoring the box's own
/// width property (automatic minimum size, min-width:min-content,
/// aspect-ratio contribution floor).
fn min_content_width_raw(
    b: &LayoutBox,
    height_basis: Option<f32>,
    forced_h: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    min_content_width_inner(b, height_basis, forced_h, true, ctx)
}

fn min_content_width_inner(
    b: &LayoutBox,
    height_basis: Option<f32>,
    forced_h: Option<f32>,
    ignore_width: bool,
    ctx: &Ctx,
) -> f32 {
    if !ignore_width {
        if let Some(raw) = &b.styles.width {
        match sizing_keyword(raw) {
            Some(SizingKw::MaxContent) | Some(SizingKw::FitContent(_)) => {
                return natural_width_hb(b, height_basis, forced_h, ctx)
            }
            Some(SizingKw::MinContent) | Some(SizingKw::Stretch(_)) => {}
            None => {
                if let Some(w) = definite_width_value(b, None, ctx) {
                    return w.max(0.0);
                }
            }
        }
        }
    }
    let own_def_h = forced_h.map(|h| clamp_forced_height(b, h, ctx)).or_else(|| definite_height_value(b, height_basis, ctx));
    // Transferred size: a definite height plus a ratio gives
    // a definite inline size, so the min-content contribution
    // is at least that (an aspect-ratio box with height:20px
    // and a percentage-sized child contributes 20px, not the
    // child's zero min-content). Content may exceed it.
    let mut transferred_floor = 0.0f32;
    if let Some(h) = own_def_h {
        if let Some(w) = width_from_height(b, h, ctx) {
            if b.children.is_empty() && b.text.is_none() {
                return clamp_intrinsic_width(b, w, ctx);
            }
            if b.styles.aspect_ratio.is_some() {
                transferred_floor = w;
            }
        }
    }
    // A ratio-only replaced box has a zero min-content
    // contribution (no intrinsic size to floor at).
    if b.tag == "svg" && ratio_only_replaced(b, ctx) && b.styles.width.is_none() {
        return clamp_intrinsic_width(b, extras_estimate_w(b, ctx), ctx);
    }
    // A replaced box with a percentage width or max-width
    // has a zero min-content contribution: the percentage
    // resolves against the (indefinite) containing size.
    if is_replaced(b)
        && (b.styles.width.as_ref().map(|x| x.contains('%')).unwrap_or(false)
            || b.styles.max_width.as_ref().map(|x| x.contains('%')).unwrap_or(false)
            || (b.tag == "svg"
                && b.styles.width.is_none()
                && b.attr("width").map(|x| x.trim().ends_with('%')).unwrap_or(false)))
    {
        return clamp_intrinsic_width(b, extras_estimate_w(b, ctx), ctx);
    }
    let content = min_content_content_width(b, height_basis, forced_h, ctx);
    let mut w = content + extras_estimate_w(b, ctx) + scrollbar_thickness(b).1;
    // Transferred min-content through the ratio from a
    // definite min/max-height constraint.
    if intrinsic_ratio(b, ctx).is_some()
        && (b.styles.height.is_none()
            || b.styles.height.as_ref().map(|x| sizing_keyword(x).is_some()).unwrap_or(false))
        && (b.styles.min_height.is_some() || b.styles.max_height.is_some())
    {
        // Tentative height from the max-content width,
        // clamped by min/max-height, transferred back.
        let max_w = natural_content_width_hb(b, height_basis, forced_h, ctx) + extras_estimate_w(b, ctx);
        if let Some(h) = height_from_width(b, max_w, ctx) {
            let mut clamped = h;
            if let Some(max_h) = definite_minmax_value(
                &b.styles.max_height, height_basis,
                extras_estimate_h(b, ctx), b.styles.box_sizing_border, b, ctx,
            ) {
                clamped = clamped.min(max_h);
            }
            if let Some(min_h) = definite_minmax_value(
                &b.styles.min_height, height_basis,
                extras_estimate_h(b, ctx), b.styles.box_sizing_border, b, ctx,
            ) {
                clamped = clamped.max(min_h);
            }
            if (clamped - h).abs() > 0.01 {
                if let Some(w2) = width_from_height(b, clamped, ctx) {
                    w = if is_replaced(b) { w2 } else { w.max(w2) };
                }
            }
        }
    }
    clamp_intrinsic_width(b, w.max(transferred_floor), ctx)
}

/// One unbreakable atom of an inline run for min-content
/// sizing: a word (or hyphen segment), a space, or an atomic
/// inline box, with the start/end extras (margin, border,
/// padding) of any inline boxes beginning/ending on it.
struct MinAtom {
    width: f32,
    left_extra: f32,
    right_extra: f32,
    is_space: bool,
    is_br: bool,
    is_atomic: bool,
    break_before: bool,
    ends_hyphen: bool,
}

fn inline_side_extra(b: &LayoutBox, side: usize, ctx: &Ctx) -> f32 {
    let margin = eval(&b.styles.margin[side], 0.0, b.styles.font_size, ctx)
        .unwrap_or(0.0);
    let padding = eval(&b.styles.padding[side], 0.0, b.styles.font_size, ctx)
        .unwrap_or(0.0)
        .max(0.0);
    let border = if matches!(b.styles.border_style[side].as_str(), "none" | "hidden") {
        0.0
    } else {
        eval(&b.styles.border_width[side], 0.0, b.styles.font_size, ctx)
            .unwrap_or(0.0)
            .max(0.0)
    };
    margin + padding + border
}

fn collect_min_atoms(
    b: &LayoutBox,
    height_basis: Option<f32>,
    ctx: &Ctx,
    atoms: &mut Vec<MinAtom>,
) {
    if b.box_type == BoxType::None || b.is_out_of_flow() {
        return;
    }
    if b.tag == "br" {
        atoms.push(MinAtom {
            width: 0.0, left_extra: 0.0, right_extra: 0.0,
            is_space: false, is_br: true, is_atomic: false,
            break_before: true,
            ends_hyphen: false,
        });
        return;
    }
    if let Some(text) = &b.text {
        if matches!(b.styles.white_space, WhiteSpace::Nowrap | WhiteSpace::Pre) {
            atoms.push(MinAtom {
                width: text_width(b, text),
                left_extra: 0.0, right_extra: 0.0,
                is_space: false, is_br: false, is_atomic: false,
                break_before: false,
                ends_hyphen: false,
            });
            return;
        }
        if b.styles.break_word {
            for ch in text.chars() {
                if is_css_space(ch) {
                    atoms.push(MinAtom {
                        width: text_width(b, " "),
                        left_extra: 0.0, right_extra: 0.0,
                        is_space: true, is_br: false, is_atomic: false,
                        break_before: false, ends_hyphen: false,
                    });
                } else {
                    atoms.push(MinAtom {
                        width: text_width(b, &alloc::string::String::from(ch)),
                        left_extra: 0.0, right_extra: 0.0,
                        is_space: false, is_br: false, is_atomic: false,
                        break_before: true, ends_hyphen: ch == '-',
                    });
                }
            }
            return;
        }
        // Words, spaces, and hyphen segments (a break
        // opportunity follows a hyphen).
        let mut cur = String::new();
        let mut cur_space = false;
        let mut break_next = false;
        let flush = |cur: &mut String, cur_space: bool, break_next: &mut bool,
                     atoms: &mut Vec<MinAtom>| {
            if cur.is_empty() {
                return;
            }
            if cur_space {
                atoms.push(MinAtom {
                    width: text_width(b, " "),
                    left_extra: 0.0, right_extra: 0.0,
                    is_space: true, is_br: false, is_atomic: false,
                    break_before: false,
                    ends_hyphen: false,
                });
                *break_next = true;
            } else {
                for seg in cur.split_inclusive('-') {
                    if seg.is_empty() {
                        continue;
                    }
                    atoms.push(MinAtom {
                        width: text_width(b, seg),
                        left_extra: 0.0, right_extra: 0.0,
                        is_space: false, is_br: false, is_atomic: false,
                        break_before: *break_next,
                        ends_hyphen: seg.ends_with('-'),
                    });
                    *break_next = seg.ends_with('-');
                }
            }
            cur.clear();
        };
        for ch in text.chars() {
            let sp = is_css_space(ch);
            if !cur.is_empty() && sp != cur_space {
                flush(&mut cur, cur_space, &mut break_next, atoms);
            }
            cur_space = sp;
            cur.push(ch);
        }
        flush(&mut cur, cur_space, &mut break_next, atoms);
        return;
    }
    // A decorated inline box fragments like a plain inline
    // box: its start extras belong to the first segment and
    // its end extras to the last, so a negative start margin
    // must not shrink a middle segment's min-content width
    // (negative-margin-inline-005/006: subtracting both
    // margins from the widest word under-sized the box).
    // Only boxes layout would fragment (inline_expandable)
    // expand here; the rest stay atomic.
    if (b.box_type == BoxType::Inline
        || (b.inline_decorated
            && inline_expandable(b, b.styles.direction_rtl)))
        && b.children.iter().all(|c| {
            c.box_type == BoxType::None || c.is_out_of_flow()
                || c.is_inline_level()
        })
    {
        let start = atoms.len();
        for child in &b.children {
            collect_min_atoms(child, height_basis, ctx, atoms);
        }
        if atoms.len() > start {
            atoms[start].left_extra += inline_side_extra(b, 3, ctx);
            let last = atoms.len() - 1;
            atoms[last].right_extra += inline_side_extra(b, 1, ctx);
        }
        return;
    }
    // Atomic inline-level box (or a block-level box nested in
    // inline content): its min-content width plus margins.
    atoms.push(MinAtom {
        width: min_content_width_hb(b, height_basis, None, ctx)
            + margin_estimate(b, ctx),
        left_extra: 0.0, right_extra: 0.0,
        is_space: false, is_br: false, is_atomic: true,
        break_before: true,
        ends_hyphen: false,
    });
}

/// Min-content width of an inline run: the widest unbreakable
/// segment between break opportunities, with inline start/end
/// margins counted on the segments they belong to (a negative
/// end margin lets the last segment project past the edge).
fn inline_run_min_width(atoms: &[MinAtom]) -> f32 {
    let mut widest = 0.0f32;
    let mut seg: Vec<&MinAtom> = Vec::new();
    let flush = |seg: &mut Vec<&MinAtom>, widest: &mut f32| {
        let mut total = 0.0f32;
        let n = seg.len();
        for (i, atom) in seg.iter().enumerate() {
            total += atom.left_extra + atom.right_extra;
            // Collapsible spaces at the segment edges do not
            // count (their owner extras still do).
            let edge_space = atom.is_space
                && (seg[..i].iter().all(|a| a.is_space)
                    || seg[i + 1..n].iter().all(|a| a.is_space));
            if !edge_space {
                total += atom.width;
            }
        }
        *widest = widest.max(total);
        seg.clear();
    };
    for atom in atoms {
        if atom.is_br {
            flush(&mut seg, &mut widest);
            continue;
        }
        let prev_atomic = seg.last().map(|a| a.is_atomic).unwrap_or(false);
        // A space atom is a break opportunity after it, even
        // when the following word is a separate text atom
        // (split_text_children) with no break_before flag.
        let prev_space = seg.last().map(|a| a.is_space).unwrap_or(false);
        // A break opportunity follows a hyphen even when the
        // next segment is a separate text node/element
        // (negative-margin-inline-006 min-content).
        let prev_hyphen = seg.last().map(|a| a.ends_hyphen).unwrap_or(false);
        if !seg.is_empty()
            && (atom.break_before || atom.is_atomic || prev_atomic || prev_space || prev_hyphen)
            && !atom.is_space
        {
            flush(&mut seg, &mut widest);
        }
        seg.push(atom);
    }
    flush(&mut seg, &mut widest);
    widest.max(0.0)
}

fn min_content_content_width(
    b: &LayoutBox,
    height_basis: Option<f32>,
    forced_h: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    if b.text.is_some() && b.styles.is_vertical() {
        return b.styles.line_height(ctx);
    }
    if let Some(text) = &b.text {
        return match b.styles.white_space {
            WhiteSpace::Nowrap | WhiteSpace::Pre | WhiteSpace::PreWrap => {
                natural_content_width(b, ctx)
            }
            _ => {
                if b.styles.break_word {
                    text.chars()
                        .filter(|c| !c.is_whitespace())
                        .map(|c| text_width(b, &alloc::string::String::from(c)))
                        .fold(0.0f32, f32::max)
                } else {
                    collapse_ws(text)
                        .split(' ')
                        .filter(|w| !w.is_empty())
                        .flat_map(|w| w.split_inclusive('-'))
                        .filter(|w| !w.is_empty())
                        .map(|w| text_width(b, w))
                        .fold(0.0f32, f32::max)
                }
            }
        };
    }
    if b.image.is_some() || b.control.is_some() || b.svg.is_some()
        || matches!(b.tag.as_str(), "img" | "canvas" | "video" | "iframe" | "embed" | "object" | "input" | "br")
            && !object_fallback(b)
    {
        return natural_content_width(b, ctx);
    }
    if b.children.is_empty() {
        if b.styles.is_vertical() && b.attr("contenteditable").is_some() {
            return b.styles.line_height(ctx);
        }
        return 0.0;
    }
    if is_math_tag(&b.tag) && !matches!(b.box_type, BoxType::Flex | BoxType::InlineFlex | BoxType::Grid | BoxType::InlineGrid) {
        return math_natural_width(b, ctx);
    }
    let own_def_h = forced_h.map(|h| clamp_forced_height(b, h, ctx)).or_else(|| definite_height_value(b, height_basis, ctx));
    let child_basis = own_def_h.map(|h| (h - extras_estimate_h(b, ctx)).max(0.0));
    if b.styles.is_vertical()
        && matches!(b.box_type, BoxType::Block | BoxType::InlineBlock)
    {
        // Block size: block children sum; an inline run can
        // wrap to a single line's thickness.
        let mut total = 0.0f32;
        let mut in_run = false;
        for child in &b.children {
            if child.is_out_of_flow() || child.box_type == BoxType::None {
                continue;
            }
            if child.is_inline_level() {
                if !in_run && !is_whitespace_text(child) {
                    total += b.styles.line_height(ctx);
                    in_run = true;
                }
            } else {
                in_run = false;
                total += min_content_width_hb(child, child_basis, None, ctx)
                    + margin_estimate(child, ctx);
            }
        }
        if total == 0.0 && b.attr("contenteditable").is_some() {
            return b.styles.line_height(ctx);
        }
        return total;
    }
    match b.box_type {
        BoxType::Flex | BoxType::InlineFlex => {
            let logical_row = matches!(b.styles.flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
            let items: Vec<&LayoutBox> = b.children.iter().filter(|c| {
                !c.is_out_of_flow() && !is_whitespace_text(c)
                    && !(c.styles.visibility_collapse && (logical_row || b.styles.flex_wrap))
            }).collect();
            if items.is_empty() && b.styles.is_vertical()
                && b.attr("contenteditable").is_some()
            {
                return b.styles.line_height(ctx);
            }
            // Physical row: logical row in horizontal writing,
            // logical column in vertical writing.
            let row = logical_row != b.styles.is_vertical();
            if row && !b.styles.flex_wrap {
                // Main gap property follows the logical axis;
                // its percentage basis (the indefinite width)
                // resolves to 0 in intrinsic sizing.
                let gap = gap_value(
                    if logical_row { &b.styles.column_gap } else { &b.styles.row_gap },
                    b, 0.0, ctx,
                );
                let mut total = gap * (items.len().saturating_sub(1)) as f32;
                for item in &items {
                    total += flex_item_width_contribution(item, b, child_basis, true, ctx)
                        + margin_estimate(item, ctx);
                }
                total
            } else {
                items
                    .iter()
                    .map(|i| {
                        flex_item_width_contribution(i, b, child_basis, true, ctx)
                            + margin_estimate(i, ctx)
                    })
                    .fold(0.0, f32::max)
            }
        }
        BoxType::Grid | BoxType::InlineGrid => {
            let cols = grid_tracks(b.styles.grid_template_columns.as_deref(), b, None, 0.0, ctx);
            if cols.is_empty() {
                return b.children.iter().map(|c| min_content_width(c, ctx)).fold(0.0, f32::max);
            }
            let gap = gap_value(&b.styles.column_gap, b, 0.0, ctx);
            let mut total = gap * (cols.len().saturating_sub(1)) as f32;
            for (ci, track) in cols.iter().enumerate() {
                total += match track.kind {
                    TrackKind::Fixed(v) => v,
                    _ => b
                        .children
                        .iter()
                        .skip(ci)
                        .step_by(cols.len())
                        .map(|c| min_content_width(c, ctx))
                        .fold(track.min, f32::max),
                };
            }
            total
        }
        BoxType::Table | BoxType::InlineTable => table_min_width(b, ctx),
        _ => {
            // Block: widest block child, or widest unbreakable
            // segment of an inline run (inline start/end
            // margins belong to the segments they start/end).
            let mut widest = 0.0f32;
            let mut atoms: Vec<MinAtom> = Vec::new();
            for child in &b.children {
                if child.is_out_of_flow() || child.box_type == BoxType::None {
                    continue;
                }
                if child.is_inline_level() && child.styles.float == Float::None {
                    collect_min_atoms(child, child_basis, ctx, &mut atoms);
                } else {
                    widest = widest.max(inline_run_min_width(&atoms));
                    atoms.clear();
                    widest = widest.max(
                        min_content_width_hb(child, child_basis, None, ctx)
                            + margin_estimate(child, ctx),
                    );
                }
            }
            widest.max(inline_run_min_width(&atoms))
        }
    }
}


/// Explicit min/max-width clamp (border-box), keyword limits
/// resolved against the content, percentages only against a
/// definite basis. Min wins over max.
fn clamp_explicit_width(item: &LayoutBox, mut w: f32, basis: Option<f32>, ctx: &Ctx) -> f32 {
    let extras = extras_estimate_w_basis(item, basis.unwrap_or(0.0), ctx);
    let val = |raw: &Option<String>| -> Option<f32> {
        let raw = raw.as_ref()?;
        match sizing_keyword(raw) {
            Some(SizingKw::MinContent) => Some(min_content_width_raw(item, None, None, ctx)),
            Some(SizingKw::MaxContent) | Some(SizingKw::FitContent(_)) => {
                Some(natural_width_content_raw(item, None, None, ctx))
            }
            Some(SizingKw::Stretch(_)) => None,
            None => definite_minmax_value(
                &Some(raw.clone()), basis, extras, item.styles.box_sizing_border, item, ctx,
            ),
        }
    };
    if let Some(max_w) = val(&item.styles.max_width) {
        w = w.min(max_w);
    }
    if let Some(min_w) = val(&item.styles.min_width) {
        w = w.max(min_w);
    }
    w.max(0.0)
}

fn clamp_explicit_height(
    item: &LayoutBox,
    mut h: f32,
    basis: Option<f32>,
    cross_w: f32,
    ctx: &Ctx,
) -> f32 {
    let extras = extras_estimate_h_basis(item, cross_w, ctx);
    let val = |raw: &Option<String>| -> Option<f32> {
        let raw = raw.as_ref()?;
        match sizing_keyword(raw) {
            Some(_) => Some(natural_height_raw(item, cross_w, ctx)),
            None => definite_minmax_value(
                &Some(raw.clone()), basis, extras, item.styles.box_sizing_border, item, ctx,
            ),
        }
    };
    if let Some(max_h) = val(&item.styles.max_height) {
        h = h.min(max_h);
    }
    if let Some(min_h) = val(&item.styles.min_height) {
        h = h.max(min_h);
    }
    h.max(0.0)
}

/// Cross-axis (width) size of a column flex item: definite
/// width, stretch into the available width, or fit-content,
/// clamped by min/max-width. Ratio-only replaced items
/// stretch into the available width even when not aligned
/// stretch (their intrinsic width is indefinite).
fn flex_item_cross_width(
    item: &LayoutBox,
    container: &LayoutBox,
    avail_w: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    let avail = avail_w.unwrap_or_else(|| natural_width(item, ctx));
    let align = resolve_align(
        item,
        item.styles.align_self.unwrap_or(container.styles.align_items),
        false,
    );
    let margins = margin_estimate_basis(item, avail, ctx);
    let mut w = if let Some(dw) = definite_width_value(item, Some(avail), ctx) {
        dw
    } else if let Some(kw) = item.styles.width.as_ref().and_then(|x| sizing_keyword(x)) {
        match kw {
            SizingKw::MinContent => min_content_width_raw(item, None, None, ctx),
            SizingKw::MaxContent => natural_width_content_raw(item, None, None, ctx),
            SizingKw::FitContent(limit) => {
                let max_c = natural_width_content_raw(item, None, None, ctx);
                let min_c = min_content_width_raw(item, None, None, ctx);
                let lim = match &limit {
                    Some(l) => eval(l, avail, item.styles.font_size, ctx)
                        .map(|v| v - margins)
                        .unwrap_or(avail - margins),
                    None => avail - margins,
                };
                max_c.min(min_c.max(lim))
            }
            SizingKw::Stretch(limit) => {
                let lim = match &limit {
                    Some(l) => eval(l, avail, item.styles.font_size, ctx).unwrap_or(avail),
                    None => avail,
                };
                (lim - margins).max(0.0)
            }
        }
    } else if align == Align::Stretch
        && !item.margin_auto_left
        && !item.margin_auto_right
    {
        // Stretch, unless a definite height + ratio already
        // determines the width.
        // flex-basis:content/keyword is not a definite main
        // size: the stretched cross size still determines the
        // ratio transfer (flex-basis-content canvas item).
        let aspect_definite_h = intrinsic_ratio(item, ctx).is_some()
            && flex_main_size_definite(item, f32::INFINITY);
        if aspect_definite_h {
            let max_c = natural_width(item, ctx);
            let min_c = min_content_width(item, ctx);
            max_c.min(min_c.max(avail - margins))
        } else {
            (avail - margins).max(0.0)
        }
    } else if ratio_only_replaced(item, ctx) && item.styles.width.is_none() {
        if item.tag == "svg" {
            (avail - margins).max(0.0)
        } else {
            // External ratio-only image: fitted default
            // object size, clamped to available cross size.
            natural_width_content_raw(item, None, None, ctx).min((avail - margins).max(0.0))
        }
    } else {
        let max_c = natural_width(item, ctx);
        let min_c = min_content_width(item, ctx);
        max_c.min(min_c.max(avail - margins))
    };
    w = clamp_explicit_width(item, w, Some(avail), ctx);
    w.max(0.0)
}

/// Intrinsic main-size contribution of a flex item
/// (css-flexbox intrinsic item contributions): an item that
/// cannot shrink contributes at least its base size; a
/// flexible item contributes its content size, floored by a
/// specified main size; an item that cannot grow contributes
/// at most its base size.
fn intrinsic_contribution(
    base: f32,
    specified: Option<f32>,
    content_min: f32,
    content_max: f32,
    min: bool,
    grow: f32,
    shrink: f32,
) -> f32 {
    let content = if min { content_min } else { content_max };
    if shrink <= 0.0 {
        // Inflexible in shrink: at least the flex base size,
        // the content size, and any specified main size (a
        // definite basis does not erase a larger width/height
        // from the contribution).
        base.max(content).max(specified.unwrap_or(0.0))
    } else if grow > 0.0 {
        content.max(specified.unwrap_or(0.0))
    } else {
        base.min(content.max(specified.unwrap_or(0.0)))
    }
}

/// A flex item's width contribution to its container's intrinsic
/// width. `container_content_h` is the container's definite
/// content height, if any (stretch + percentage heights).
fn flex_item_width_contribution(
    item: &LayoutBox,
    container: &LayoutBox,
    container_content_h: Option<f32>,
    min: bool,
    ctx: &Ctx,
) -> f32 {
    flex_item_width_contribution_raw(item, container, container_content_h, min, false, ctx)
}

fn flex_item_width_contribution_raw(
    item: &LayoutBox,
    container: &LayoutBox,
    container_content_h: Option<f32>,
    min: bool,
    unclamped: bool,
    ctx: &Ctx,
) -> f32 {
    // Physical main axis horizontal? flex-basis is a main size,
    // so it contributes to width only then (vertical writing
    // mode swaps the axes for a logical row container).
    let row = matches!(
        container.styles.flex_direction,
        FlexDirection::Row | FlexDirection::RowReverse
    ) != container.styles.is_vertical();
    let align = resolve_align(item, item.styles.align_self.unwrap_or(container.styles.align_items), row);
    let forced_h = if row && align == Align::Stretch && item.styles.height.is_none() {
        container_content_h.map(|h| (h - margin_estimate_v(item, ctx)).max(0.0))
    } else {
        None
    };
    if !row {
        // Cross axis: definite / fit-content width, clamped.
        let container_w = definite_width_value(container, None, ctx)
            .map(|w| (w - extras_estimate_w(container, ctx)).max(0.0));
        let w = match container_w {
            Some(avail) => flex_item_cross_width(item, container, Some(avail), ctx),
            None => {
                if let Some(dw) = definite_width_value(item, None, ctx) {
                    dw
                } else if min {
                    min_content_width_hb(item, container_content_h, forced_h, ctx)
                } else {
                    natural_width_hb(item, container_content_h, forced_h, ctx)
                }
            }
        };
        return clamp_explicit_width(item, w, container_w, ctx);
    }
    // Main axis (row).
    let container_w = definite_width_value(container, None, ctx)
        .map(|w| (w - extras_estimate_w(container, ctx)).max(0.0));
    let content_max = natural_width_content_raw(item, container_content_h, forced_h, ctx);
    let content_min = min_content_width_raw(item, container_content_h, forced_h, ctx);
    let (base, specified) = flex_base_and_specified_w(
        item, container_w, container_content_h, forced_h, content_min, content_max, min, ctx,
    );
    if unclamped {
        return base.max(0.0);
    }
    let mut contrib = intrinsic_contribution(
        base, specified, content_min, content_max, min,
        item.styles.flex_grow, item.styles.flex_shrink,
    );
    contrib = clamp_explicit_width(item, contrib, container_w, ctx);
    if item.box_type == BoxType::Table {
        // A table's used min-width is its min-content width,
        // whatever max-width / specified width say.
        contrib = contrib.max(table_min_width(item, ctx) + extras_estimate_w(item, ctx));
    }
    contrib.max(0.0)
}

/// (flex base size, specified main size if basis is auto)
/// for a row flex item, border-box widths.
fn flex_base_and_specified_w(
    item: &LayoutBox,
    container_w: Option<f32>,
    container_content_h: Option<f32>,
    forced_h: Option<f32>,
    content_min: f32,
    content_max: f32,
    min: bool,
    ctx: &Ctx,
) -> (f32, Option<f32>) {
    // For a min-content contribution the flex base size is
    // calculated under a min-content constraint: a content
    // base size is the min-content size, not max-content.
    let content_base = if min { content_min } else { content_max };
    if let Some(raw) = &item.styles.flex_basis {
        let low = raw.trim().to_ascii_lowercase();
        if low == "content" {
            return (content_base, definite_width_value(item, container_w, ctx));
        }
        if let Some(kw) = sizing_keyword(raw) {
            let base = match kw {
                SizingKw::MinContent => content_min,
                SizingKw::MaxContent => content_max,
                SizingKw::FitContent(limit) => {
                    let lim = match (&limit, container_w) {
                        (Some(l), _) => eval(l, container_w.unwrap_or(0.0), item.styles.font_size, ctx)
                            .map(|v| v - margin_estimate(item, ctx))
                            .unwrap_or(content_max),
                        (None, Some(cw)) => cw - margin_estimate(item, ctx),
                        (None, None) => content_max,
                    };
                    content_max.min(content_min.max(lim))
                }
                SizingKw::Stretch(limit) => {
                    let lim = match (&limit, container_w) {
                        (Some(l), _) => eval(l, container_w.unwrap_or(0.0), item.styles.font_size, ctx)
                            .unwrap_or(content_max),
                        (None, Some(cw)) => cw,
                        (None, None) => content_max,
                    };
                    (lim - margin_estimate(item, ctx)).max(0.0)
                }
            };
            return (base, definite_width_value(item, container_w, ctx));
        }
        if low != "auto" {
            if raw.contains('%') && container_w.is_none() {
                // Indefinite percentage basis behaves as content.
                return (content_base, definite_width_value(item, container_w, ctx));
            }
            if let Some(v) = eval(raw, container_w.unwrap_or(0.0), item.styles.font_size, ctx) {
                let base = if item.styles.box_sizing_border {
                    v
                } else {
                    v + extras_estimate_w_basis(item, container_w.unwrap_or(0.0), ctx)
                };
                return (base.max(0.0), definite_width_value(item, container_w, ctx));
            }
        }
    }
    // Basis auto: specified width, else max-content.
    if let Some(dw) = definite_width_value(item, container_w, ctx) {
        return (dw, Some(dw));
    }
    if let Some(kw) = item.styles.width.as_ref().and_then(|x| sizing_keyword(x)) {
        let base = match kw {
            SizingKw::MinContent => content_min,
            SizingKw::MaxContent => content_max,
            SizingKw::FitContent(limit) => {
                let lim = match (&limit, container_w) {
                    (Some(l), _) => eval(l, container_w.unwrap_or(0.0), item.styles.font_size, ctx)
                        .map(|v| v - margin_estimate(item, ctx))
                        .unwrap_or(content_max),
                    (None, Some(cw)) => cw - margin_estimate(item, ctx),
                    (None, None) => content_max,
                };
                content_max.min(content_min.max(lim))
            }
            SizingKw::Stretch(limit) => {
                let lim = match (&limit, container_w) {
                    (Some(l), _) => eval(l, container_w.unwrap_or(0.0), item.styles.font_size, ctx)
                        .unwrap_or(content_max),
                    (None, Some(cw)) => cw,
                    (None, None) => content_max,
                };
                (lim - margin_estimate(item, ctx)).max(0.0)
            }
        };
        return (base, Some(base));
    }
    let _ = (container_content_h, forced_h);
    (content_base, None)
}

/// A flex item's height contribution. `avail_width` is the
/// container content width (column) or an available width
/// for the item (row), when known.
fn flex_item_height_contribution(
    item: &LayoutBox,
    container: &LayoutBox,
    avail_width: Option<f32>,
    min: bool,
    ctx: &Ctx,
) -> f32 {
    let row = matches!(
        container.styles.flex_direction,
        FlexDirection::Row | FlexDirection::RowReverse
    ) != container.styles.is_vertical();
    if row {
        // Cross axis: height at the item's main size.
        if let Some(h) = definite_height_value(item, None, ctx) {
            return clamp_explicit_height(item, h, None, avail_width.unwrap_or(0.0), ctx);
        }
        let base_w = flex_item_width_contribution_raw(item, container, None, false, true, ctx);
        let mut w = base_w;
        if let Some(avail) = avail_width {
            let avail_inner = (avail - margin_estimate(item, ctx)).max(0.0);
            if avail_inner < w && item.styles.flex_shrink > 0.0 {
                w = avail_inner;
            }
        }
        if let Some(dw) = definite_width_value(item, avail_width, ctx) {
            w = dw;
        }
        let h = natural_height(item, w, ctx);
        return clamp_explicit_height(item, h, None, w, ctx);
    }
    // Main axis (column).
    let container_h = definite_height_value(container, None, ctx)
        .map(|h| (h - extras_estimate_h(container, ctx)).max(0.0));
    let cross_w = flex_item_cross_width(item, container, avail_width, ctx);
    let content_max = natural_height_raw(item, cross_w, ctx);
    let min_cross_w = {
        let align = resolve_align(
            item,
            item.styles.align_self.unwrap_or(container.styles.align_items),
            false,
        );
        if align == Align::Stretch || definite_width_value(item, avail_width, ctx).is_some() {
            cross_w
        } else {
            clamp_explicit_width(
                item,
                min_content_width(item, ctx),
                avail_width,
                ctx,
            )
        }
    };
    let content_min = natural_height_raw(item, min_cross_w, ctx);
    let (base, specified) = flex_base_and_specified_h(
        item, container_h, avail_width, content_min, content_max, min, ctx,
    );
    let mut contrib = intrinsic_contribution(
        base, specified, content_min, content_max, min,
        item.styles.flex_grow, item.styles.flex_shrink,
    );
    contrib = clamp_explicit_height(item, contrib, container_h, cross_w, ctx);
    contrib.max(0.0)
}

/// (flex base size, specified main size if basis is auto)
/// for a column flex item, border-box heights.
fn flex_base_and_specified_h(
    item: &LayoutBox,
    container_h: Option<f32>,
    avail_width: Option<f32>,
    content_min: f32,
    content_max: f32,
    min: bool,
    ctx: &Ctx,
) -> (f32, Option<f32>) {
    let content_base = if min { content_min } else { content_max };
    if let Some(raw) = &item.styles.flex_basis {
        let low = raw.trim().to_ascii_lowercase();
        if low == "content" {
            return (content_base, definite_height_value(item, container_h, ctx));
        }
        if let Some(kw) = sizing_keyword(raw) {
            let base = match kw {
                SizingKw::MinContent => content_min,
                SizingKw::MaxContent => content_max,
                SizingKw::FitContent(limit) => {
                    let lim = match (&limit, container_h) {
                        (Some(l), _) => eval(l, container_h.unwrap_or(0.0), item.styles.font_size, ctx)
                            .map(|v| v - margin_estimate_v(item, ctx))
                            .unwrap_or(content_max),
                        (None, Some(ch)) => ch - margin_estimate_v(item, ctx),
                        (None, None) => content_max,
                    };
                    content_max.min(content_min.max(lim))
                }
                SizingKw::Stretch(limit) => {
                    let lim = match (&limit, container_h) {
                        (Some(l), _) => eval(l, container_h.unwrap_or(0.0), item.styles.font_size, ctx)
                            .unwrap_or(content_max),
                        (None, Some(ch)) => ch,
                        (None, None) => content_max,
                    };
                    (lim - margin_estimate_v(item, ctx)).max(0.0)
                }
            };
            return (base, definite_height_value(item, container_h, ctx));
        }
        if low != "auto" {
            if raw.contains('%') && container_h.is_none() {
                return (content_base, definite_height_value(item, container_h, ctx));
            }
            if let Some(v) = eval(raw, container_h.unwrap_or(0.0), item.styles.font_size, ctx) {
                let base = if item.styles.box_sizing_border {
                    v
                } else {
                    v + extras_estimate_h_basis(item, avail_width.unwrap_or(0.0), ctx)
                };
                return (base.max(0.0), definite_height_value(item, container_h, ctx));
            }
        }
    }
    if let Some(dh) = definite_height_value(item, container_h, ctx) {
        return (dh, Some(dh));
    }
    if let Some(kw) = item.styles.height.as_ref().and_then(|x| sizing_keyword(x)) {
        let base = match kw {
            SizingKw::MinContent => content_min,
            SizingKw::MaxContent => content_max,
            SizingKw::FitContent(limit) => {
                let lim = match (&limit, container_h) {
                    (Some(l), _) => eval(l, container_h.unwrap_or(0.0), item.styles.font_size, ctx)
                        .map(|v| v - margin_estimate_v(item, ctx))
                        .unwrap_or(content_max),
                    (None, Some(ch)) => ch - margin_estimate_v(item, ctx),
                    (None, None) => content_max,
                };
                content_max.min(content_min.max(lim))
            }
            SizingKw::Stretch(limit) => {
                let lim = match (&limit, container_h) {
                    (Some(l), _) => eval(l, container_h.unwrap_or(0.0), item.styles.font_size, ctx)
                        .unwrap_or(content_max),
                    (None, Some(ch)) => ch,
                    (None, None) => content_max,
                };
                (lim - margin_estimate_v(item, ctx)).max(0.0)
            }
        };
        return (base, Some(base));
    }
    (content_base, None)
}

fn edge_estimate(raw: &[String; 4], b: &LayoutBox, ctx: &Ctx) -> f32 {
    let basis = b.pct_inline_basis.unwrap_or(0.0);
    let l = eval(&raw[3], basis, b.styles.font_size, ctx).unwrap_or(0.0);
    let r = eval(&raw[1], basis, b.styles.font_size, ctx).unwrap_or(0.0);
    (l + r).max(0.0)
}

fn natural_content_width(b: &LayoutBox, ctx: &Ctx) -> f32 {
    natural_content_width_hb(b, None, None, ctx)
}

fn natural_content_width_hb(
    b: &LayoutBox,
    height_basis: Option<f32>,
    forced_h: Option<f32>,
    ctx: &Ctx,
 ) -> f32 {
    if b.text.is_some() && b.styles.is_vertical() {
        return b.styles.line_height(ctx);
    }
    if let Some(text) = &b.text {
        return match b.styles.white_space {
            WhiteSpace::Pre | WhiteSpace::PreWrap => text
                .split('\n')
                .map(|line| text_width(b, line))
                .fold(0.0f32, f32::max),
            _ => {
                let collapsed = collapse_ws(text);
                if collapsed.is_empty() && !text.is_empty() {
                    // A lone space atom between words: collapse_ws
                    // trims it to "", but it must still advance.
                    text_width(b, " ")
                } else {
                    text_width(b, &collapsed)
                }
            }
        };
    }
    if b.image.is_some() {
        if let Some(img) = &b.image {
            return img_intrinsic_width(img);
        }
    }
    if let Some(control) = &b.control {
        return control_natural_width(b, control, ctx);
    }
    match b.tag.as_str() {
        "svg" => return svg_intrinsic(b, ctx).0,
        "canvas" | "video" | "iframe" | "embed" | "object" if !object_fallback(b) => {
            return b.attr("width").and_then(|w| w.parse().ok()).unwrap_or(300.0);
        }
        "img" => {
            return b.attr("width").and_then(|w| w.trim_end_matches("px").parse().ok()).unwrap_or(0.0);
        }
        "br" => return 0.0,
        "input" => return 170.0,
        _ => {}
    }
    if b.children.is_empty() {
        if b.styles.is_vertical() && b.attr("contenteditable").is_some() {
            return b.styles.line_height(ctx);
        }
        return 0.0;
    }
    if is_math_tag(&b.tag) && !matches!(b.box_type, BoxType::Flex | BoxType::InlineFlex | BoxType::Grid | BoxType::InlineGrid) {
        return math_natural_width(b, ctx);
    }
    if b.styles.is_vertical()
        && matches!(b.box_type, BoxType::Block | BoxType::InlineBlock)
    {
        // Max-content block size (width): block-level children
        // stack along the block axis, so their widths sum; an
        // inline run contributes one line thickness per line
        // (lines wrap against a definite inline size/height).
        let own_def_h = forced_h.map(|h| clamp_forced_height(b, h, ctx)).or_else(|| definite_height_value(b, height_basis, ctx));
        let child_basis = own_def_h.map(|h| (h - extras_estimate_h(b, ctx)).max(0.0));
        let mut total = 0.0f32;
        // (atom inline length, is_space, is_br)
        let mut run_atoms: Vec<(f32, bool, bool)> = Vec::new();
        let mut run_thick = 0.0f32;
        let flush = |total: &mut f32,
                     run_atoms: &mut Vec<(f32, bool, bool)>,
                     run_thick: &mut f32| {
            if !run_atoms.is_empty() {
                let lines = match child_basis {
                    Some(h) if h > 0.0 => {
                        let mut lines = 1.0f32;
                        let mut cur = 0.0f32;
                        for &(len, is_space, is_br) in run_atoms.iter() {
                            if is_br {
                                lines += 1.0;
                                cur = 0.0;
                                continue;
                            }
                            if cur > 0.0 && !is_space && cur + len > h + 0.5 {
                                lines += 1.0;
                                cur = len;
                            } else if !(cur == 0.0 && is_space) {
                                cur += len;
                            }
                        }
                        lines
                    }
                    _ => 1.0
                        + run_atoms.iter().filter(|a| a.2).count() as f32,
                };
                *total += lines * (*run_thick).max(b.styles.line_height(ctx));
            }
            run_atoms.clear();
            *run_thick = 0.0;
        };
        for child in &b.children {
            if child.is_out_of_flow() || child.box_type == BoxType::None {
                continue;
            }
            if child.is_inline_level() {
                if is_whitespace_text(child) {
                    if !run_atoms.is_empty() {
                        run_atoms.push((text_width(child, " "), true, false));
                    }
                    continue;
                }
                if child.tag == "br" {
                    run_atoms.push((0.0, false, true));
                    run_thick = run_thick.max(b.styles.line_height(ctx));
                    continue;
                }
                run_atoms.push((
                    natural_height(child, 0.0, ctx)
                        + margin_estimate_v(child, ctx),
                    false,
                    false,
                ));
                run_thick = run_thick.max(
                    natural_width_hb(child, child_basis, None, ctx)
                        + margin_estimate(child, ctx),
                );
            } else {
                flush(&mut total, &mut run_atoms, &mut run_thick);
                total += natural_width_hb(child, child_basis, None, ctx)
                    + margin_estimate(child, ctx);
            }
        }
        flush(&mut total, &mut run_atoms, &mut run_thick);
        if total == 0.0 && b.attr("contenteditable").is_some() {
            return b.styles.line_height(ctx);
        }
        return total;
    }
    match b.box_type {
        BoxType::Flex | BoxType::InlineFlex => {
            let row_dir = matches!(b.styles.flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
            let mut items: Vec<&LayoutBox> = b.children.iter().filter(|c| {
                !c.is_out_of_flow() && !is_whitespace_text(c)
                    && !(c.styles.visibility_collapse && (row_dir || b.styles.flex_wrap))
            }).collect();
            if items.is_empty() && b.styles.is_vertical()
                && b.attr("contenteditable").is_some()
            {
                return b.styles.line_height(ctx);
            }
            // Order-modified document order (col-wrap intrinsic
            // sizing depends on it).
            items.sort_by_key(|c| c.styles.order);
            let own_def_h = forced_h.map(|h| clamp_forced_height(b, h, ctx)).or_else(|| definite_height_value(b, height_basis, ctx));
            let content_h = own_def_h
                .map(|h| (h - extras_estimate_h(b, ctx)).max(0.0))
                .or_else(|| {
                    // Column wrap against a definite max-height.
                    b.styles.max_height.as_ref().and_then(|raw| {
                        if sizing_keyword(raw).is_some()
                            || (raw.contains('%') && height_basis.is_none())
                        {
                            None
                        } else {
                            eval(raw, height_basis.unwrap_or(0.0), b.styles.font_size, ctx).map(|v| {
                                if b.styles.box_sizing_border {
                                    (v - extras_estimate_h(b, ctx)).max(0.0)
                                } else {
                                    v
                                }
                            })
                        }
                    })
                });
            let logical_row = matches!(b.styles.flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
            if logical_row != b.styles.is_vertical() {
                // Physical row: item widths sum along the axis.
                // Main gap property follows the logical axis;
                // a percentage gap against the indefinite
                // width being computed is treated as normal.
                let gap = gap_value(
                    if logical_row { &b.styles.column_gap } else { &b.styles.row_gap },
                    b, 0.0, ctx,
                );
                let sizes: Vec<f32> = items
                    .iter()
                    .map(|item| {
                        flex_item_width_contribution(item, b, content_h, false, ctx)
                            + margin_estimate(item, ctx)
                    })
                    .collect();
                if b.styles.flex_wrap_balance {
                    if let Some(k) = b.styles.flex_line_count {
                        if k > 1 && sizes.len() > 1 {
                            let floored: Vec<f32> =
                                sizes.iter().map(|v| v.max(0.0)).collect();
                            return balance_partition(&floored, gap, k)
                                .iter()
                                .map(|line| {
                                    line.iter().map(|&p| sizes[p]).sum::<f32>()
                                        + gap * (line.len().saturating_sub(1)) as f32
                                })
                                .fold(0.0, f32::max);
                        }
                    }
                }
                let total = sizes.iter().sum::<f32>()
                    + gap * (sizes.len().saturating_sub(1)) as f32;
                if b.styles.flex_wrap {
                    // Max-content must not fall below the
                    // largest item's outer size (negative
                    // margins can pull the sum under it).
                    total.max(sizes.iter().copied().fold(0.0, f32::max))
                } else {
                    total
                }
            } else if b.styles.flex_wrap {
                // Main gap percentage resolves against the
                // definite height (block size in horizontal
                // writing, inline size in vertical); cross
                // gap against the indefinite width is normal.
                let main_gap = gap_value(
                    if logical_row { &b.styles.column_gap } else { &b.styles.row_gap },
                    b, content_h.unwrap_or(0.0), ctx,
                );
                let cross_gap = gap_value(
                    if logical_row { &b.styles.row_gap } else { &b.styles.column_gap },
                    b, 0.0, ctx,
                );
                let widths: Vec<f32> = items
                    .iter()
                    .map(|i| {
                        flex_item_width_contribution(i, b, content_h, false, ctx)
                            + margin_estimate(i, ctx)
                    })
                    .collect();
                let heights: Vec<f32> = items
                    .iter()
                    .map(|i| {
                        flex_item_height_contribution(i, b, None, false, ctx)
                            + margin_estimate_v(i, ctx)
                    })
                    .collect();
                if b.styles.flex_wrap_balance && items.len() > 1 {
                    // Balanced columns: at least the greedy
                    // column count for a definite height, at
                    // least flex-line-count.
                    let greedy = match content_h {
                        Some(ch) => {
                            let mut cols = 1usize;
                            let mut col_h = 0.0f32;
                            let mut col_items = 0usize;
                            for &ih in &heights {
                                let added = if col_items == 0 { ih } else { ih + main_gap };
                                if col_items > 0 && col_h + added > ch + 0.5 {
                                    cols += 1;
                                    col_h = ih;
                                    col_items = 1;
                                } else {
                                    col_h += added;
                                    col_items += 1;
                                }
                            }
                            cols
                        }
                        None => 1,
                    };
                    let k = greedy.max(b.styles.flex_line_count.unwrap_or(0));
                    if k > 1 {
                        let floored: Vec<f32> =
                            heights.iter().map(|v| v.max(0.0)).collect();
                        let cols = balance_partition(&floored, main_gap, k);
                        let total: f32 = cols
                            .iter()
                            .map(|col| {
                                col.iter().map(|&p| widths[p]).fold(0.0, f32::max)
                            })
                            .sum();
                        return total
                            + cross_gap * (cols.len().saturating_sub(1)) as f32;
                    }
                }
                // Percentage column-gap in a vertical row
                // container resolves against the used inline
                // size (item heights summed at 0% gap), which
                // can then force wrapping into more columns.
                let pct_wrap_h = if content_h.is_none()
                    && logical_row
                    && b.styles.is_vertical()
                    && b.styles.column_gap.as_ref().map(|g| g.contains('%')).unwrap_or(false)
                {
                    Some(heights.iter().sum::<f32>())
                } else {
                    None
                };
                let main_gap = if let Some(ch) = pct_wrap_h {
                    gap_value(&b.styles.column_gap, b, ch, ctx)
                } else {
                    main_gap
                };
                if let Some(ch) = content_h.or(pct_wrap_h) {
                    // Column wrap with a definite height: simulate
                    // columns; max-content width is the sum of the
                    // column widths plus cross gaps.
                    let mut total = 0.0f32;
                    let mut col_w = 0.0f32;
                    let mut col_h = 0.0f32;
                    let mut col_items = 0usize;
                    for (iw, ih) in widths.iter().zip(heights.iter()) {
                        let added = if col_items == 0 { *ih } else { *ih + main_gap };
                        if col_items > 0 && col_h + added > ch + 0.5 {
                            total += col_w + cross_gap;
                            col_w = *iw;
                            col_h = *ih;
                            col_items = 1;
                        } else {
                            col_w = col_w.max(*iw);
                            col_h += added;
                            col_items += 1;
                        }
                    }
                    total + col_w
                } else {
                    widths.iter().copied().fold(0.0, f32::max)
                }
            } else {
                items
                    .iter()
                    .map(|i| {
                        flex_item_width_contribution(i, b, content_h, false, ctx)
                            + margin_estimate(i, ctx)
                    })
                    .fold(0.0, f32::max)
            }
        }
        BoxType::Grid | BoxType::InlineGrid => {
            let cols = grid_tracks(b.styles.grid_template_columns.as_deref(), b, None, 0.0, ctx);
            if cols.is_empty() {
                return b.children.iter().map(|c| natural_width(c, ctx)).fold(0.0, f32::max);
            }
            let gap = gap_value(&b.styles.column_gap, b, 0.0, ctx);
            let mut total = gap * (cols.len().saturating_sub(1)) as f32;
            for (ci, track) in cols.iter().enumerate() {
                total += match track.kind {
                    TrackKind::Fixed(v) => v,
                    _ => b
                        .children
                        .iter()
                        .skip(ci)
                        .step_by(cols.len())
                        .map(|c| natural_width(c, ctx))
                        .fold(track.min, f32::max),
                };
            }
            total
        }
        BoxType::Table | BoxType::InlineTable => table_natural_width(b, ctx),
        _ => {
            // Block: widest block child, or widest inline run.
            let own_def_h = forced_h.map(|h| clamp_forced_height(b, h, ctx)).or_else(|| definite_height_value(b, height_basis, ctx));
            let child_basis = own_def_h.map(|h| (h - extras_estimate_h(b, ctx)).max(0.0));
            let mut widest = 0.0f32;
            let mut run = 0.0f32;
            let mut run_has_content = false;
            let mut pending_space = 0.0f32;
            // Max-content: a float and the line/BFC beside it
            // add up (the line does not wrap below the float at
            // max-content width); consecutive floats share a
            // line and add, unless cleared below earlier ones.
            let mut pending_float_w = 0.0f32;
            for child in &b.children {
                if child.is_out_of_flow() || child.box_type == BoxType::None {
                    continue;
                }
                if child.styles.float != Float::None {
                    widest = widest.max(run + pending_float_w);
                    run = 0.0;
                    run_has_content = false;
                    pending_space = 0.0;
                    if child.styles.clear != "none" && !child.styles.clear.is_empty() {
                        pending_float_w = 0.0;
                    }
                    pending_float_w += natural_width_hb(child, child_basis, None, ctx)
                        + margin_estimate(child, ctx);
                    widest = widest.max(pending_float_w);
                    continue;
                }
                if child.tag == "br" {
                    // A forced break ends the max-content run:
                    // the widest line segment wins, lines do
                    // not add up (pre/br content in a decorated
                    // inline measured as one long line).
                    widest = widest.max(run + pending_float_w);
                    run = 0.0;
                    run_has_content = false;
                    pending_space = 0.0;
                    continue;
                }
                if child.is_inline_level() {
                    if is_whitespace_text(child) {
                        if run_has_content {
                            pending_space = text_width(child, " ");
                        }
                        continue;
                    }
                    if run_has_content
                        && child
                            .text
                            .as_deref()
                            .map(|t| t.starts_with(|c: char| c.is_whitespace()))
                            .unwrap_or(false)
                        && matches!(child.styles.white_space, WhiteSpace::Normal)
                    {
                        pending_space = pending_space.max(text_width(child, " "));
                    }
                    // pending_space already accounts for a
                    // leading space on this child (set above)
                    // or a trailing space on the previous one;
                    // adding it again here double-counted the
                    // space between an inline element and
                    // following text (negative-margin-inline-
                    // 005/006 fit-content was 1ch too wide).
                    run += pending_space;
                    pending_space = 0.0;
                    run_has_content = true;
                    if let Some(text) = &child.text.clone().filter(|_| {
                        matches!(child.styles.white_space, WhiteSpace::Normal)
                    }) {
                        // Collapsed text width; edge spaces are
                        // accounted by pending_space so they trim
                        // at run edges and collapse between text
                        // nodes instead of double-counting.
                        run += text_width(child, &collapse_ws(text));
                        if text.ends_with(|c: char| c.is_whitespace())
                            && matches!(child.styles.white_space, WhiteSpace::Normal)
                        {
                            pending_space = text_width(child, " ");
                        }
                    } else {
                        run += natural_width_hb(child, child_basis, None, ctx)
                            + margin_estimate(child, ctx);
                    }
                } else {
                    widest = widest.max(run + pending_float_w);
                    run = 0.0;
                    run_has_content = false;
                    pending_space = 0.0;
                    let child_w = natural_width_hb(child, child_basis, None, ctx)
                        + margin_estimate(child, ctx);
                    widest = widest.max(if establishes_bfc(child) {
                        child_w + pending_float_w
                    } else {
                        child_w
                    });
                    pending_float_w = 0.0;
                }
            }
            widest.max(run + pending_float_w)
        }
    }
}

fn margin_estimate(b: &LayoutBox, ctx: &Ctx) -> f32 {
    // Margins may be negative: an item can take up less than
    // zero space in intrinsic sizing (flexbox negative-margins).
    let l = eval(&b.styles.margin[3], 0.0, b.styles.font_size, ctx).unwrap_or(0.0);
    let r = eval(&b.styles.margin[1], 0.0, b.styles.font_size, ctx).unwrap_or(0.0);
    l + r
}

fn margin_estimate_v(b: &LayoutBox, ctx: &Ctx) -> f32 {
    let t = eval(&b.styles.margin[0], 0.0, b.styles.font_size, ctx).unwrap_or(0.0);
    let bot = eval(&b.styles.margin[2], 0.0, b.styles.font_size, ctx).unwrap_or(0.0);
    t + bot
}

fn gap_value(raw: &Option<String>, b: &LayoutBox, basis: f32, ctx: &Ctx) -> f32 {
    // Percentage gaps resolve against the container's content
    // size in the gap's axis (column-gap: width, row-gap:
    // height; indefinite height basis is 0).
    raw.as_ref()
        .and_then(|g| eval(g, basis, b.styles.font_size, ctx))
        .unwrap_or(0.0)
        .max(0.0)
}

fn collapse_ws(text: &str) -> String {
    let mut out = String::new();
    let mut last_space = true;
    for ch in text.chars() {
        if is_css_space(ch) {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    String::from(out.trim_matches(' '))
}

fn control_natural_width(b: &LayoutBox, control: &Control, ctx: &Ctx) -> f32 {
    let fs = b.styles.font_size;
    let char_w = fs * 0.6;
    match control.kind.as_str() {
        "checkbox" | "radio" => 13.0,
        "range" => 129.0,
        "color" => 44.0,
        "hidden" => 0.0,
        "submit" | "reset" | "button" if b.tag == "input" => {
            let label = if control.value.is_empty() {
                match control.kind.as_str() {
                    "submit" => "Submit",
                    "reset" => "Reset",
                    _ => "",
                }
            } else {
                &control.value
            };
            measure_text_width(label, fs) + 12.0
        }
        "file" => 220.0,
        "select" => {
            let widest = control
                .options
                .iter()
                .map(|o| measure_text_width(o, fs))
                .fold(0.0f32, f32::max);
            widest + 28.0
        }
        "textarea" => {
            let cols: f32 = b.attr("cols").and_then(|c| c.parse().ok()).unwrap_or(20.0);
            cols * char_w + 8.0
        }
        "button" => {
            // Label children measured by caller path (children exist);
            // value fallback here.
            if b.children.is_empty() {
                measure_text_width(&control.value, fs) + 12.0
            } else {
                b.children.iter().map(|c| natural_width(c, ctx)).sum::<f32>() + 4.0
            }
        }
        _ => {
            let size: f32 = b.attr("size").and_then(|s| s.parse().ok()).unwrap_or(20.0);
            (size * char_w + 8.0).min(320.0)
        }
    }
}

fn svg_intrinsic(b: &LayoutBox, ctx: &Ctx) -> (f32, f32) {
    let viewbox = b.attr("viewBox").or_else(|| b.attr("viewbox"));
    let (mut vb_w, mut vb_h) = (0.0f32, 0.0f32);
    if let Some(vb) = viewbox {
        let nums: Vec<f32> = vb
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|p| !p.is_empty())
            .filter_map(|p| p.parse().ok())
            .collect();
        if nums.len() == 4 {
            vb_w = nums[2];
            vb_h = nums[3];
        }
    }
    // Percentage width/height attributes are not intrinsic
    // dimensions; they resolve against the containing block
    // in calculate_layout.
    let attr_w = b.attr("width")
        .filter(|w| !w.trim().ends_with('%'))
        .and_then(|w| eval(w, ctx.vw, b.styles.font_size, ctx));
    let attr_h = b.attr("height")
        .filter(|h| !h.trim().ends_with('%'))
        .and_then(|h| eval(h, ctx.vh, b.styles.font_size, ctx));
    match (attr_w, attr_h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => {
            if vb_w > 0.0 && vb_h > 0.0 {
                (w, w * vb_h / vb_w)
            } else {
                (w, 150.0)
            }
        }
        (None, Some(h)) => {
            if vb_w > 0.0 && vb_h > 0.0 {
                (h * vb_w / vb_h, h)
            } else {
                (300.0, h)
            }
        }
        (None, None) => {
            if vb_w > 0.0 && vb_h > 0.0 {
                // Ratio only, no intrinsic size: fit into
                // the 300x150 default object size.
                let r = vb_w / vb_h;
                if 300.0 / r <= 150.0 {
                    (300.0, 300.0 / r)
                } else {
                    (150.0 * r, 150.0)
                }
            } else {
                (300.0, 150.0)
            }
        }
    }
}

fn is_math_tag(tag: &str) -> bool {
    matches!(
        tag,
        "math" | "mrow" | "mfrac" | "msup" | "msub" | "msubsup" | "msqrt" | "mroot" | "mtable"
            | "mtr" | "mtd" | "mstyle" | "mfenced" | "menclose" | "mover" | "munder"
            | "munderover" | "mpadded" | "mphantom" | "msemantics"
    )
}

fn math_natural_width(b: &LayoutBox, ctx: &Ctx) -> f32 {
    match b.tag.as_str() {
        "mfrac" => {
            b.children.iter().map(|c| natural_width(c, ctx)).fold(0.0, f32::max) + 8.0
        }
        "msqrt" => {
            b.children.iter().map(|c| natural_width(c, ctx)).sum::<f32>()
                + b.styles.font_size * 0.7
        }
        "mroot" => {
            let base = b.children.first().map(|c| natural_width(c, ctx)).unwrap_or(0.0);
            base + b.styles.font_size * 0.9
        }
        "mtable" => {
            let mut cols: Vec<f32> = Vec::new();
            for row in &b.children {
                for (ci, cell) in row.children.iter().enumerate() {
                    let w = natural_width(cell, ctx) + 8.0;
                    if ci >= cols.len() {
                        cols.push(w);
                    } else {
                        cols[ci] = cols[ci].max(w);
                    }
                }
            }
            cols.iter().sum()
        }
        _ => b.children.iter().map(|c| natural_width(c, ctx)).sum(),
    }
}

// ---------------------------------------------------------------------
// Core layout dispatch
// ---------------------------------------------------------------------

/// Computed overflow pair: a visible axis computes to auto,
/// a clip axis to hidden, when the other axis is neither
/// visible nor clip (CSS Overflow).
pub fn computed_overflow(b: &LayoutBox) -> (Overflow, Overflow) {
    let scroll_container = |o: Overflow| {
        matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
    };
    let computed = |axis: Overflow, other: Overflow| {
        if scroll_container(other) {
            match axis {
                Overflow::Visible => Overflow::Auto,
                Overflow::Clip => Overflow::Hidden,
                _ => axis,
            }
        } else {
            axis
        }
    };
    (
        computed(b.styles.overflow_x, b.styles.overflow_y),
        computed(b.styles.overflow_y, b.styles.overflow_x),
    )
}

/// Union of descendant margin boxes that propagate overflow
/// to `b`, relative to b's border box. Descendants clipped
/// by an intermediate scroll container do not propagate past
/// it (per axis); abspos descendants propagate only when
/// their containing block is inside `b` (`cb_inside`), fixed
/// only under a transformed ancestor inside `b`.
fn overflow_rect(b: &LayoutBox, cb_inside: bool, fixed_inside: bool) -> (f32, f32, f32, f32) {
    // Start from the scrollport (padding box minus scrollbar
    // gutters): the gutter area itself is not scrollable
    // overflow and must not trigger the other axis's bar.
    let mut rect = (
        b.border.left + b.gutter[3],
        b.border.top + b.gutter[0],
        (b.width - b.border.right - b.gutter[1]).max(b.border.left + b.gutter[3]),
        (b.height - b.border.bottom - b.gutter[2]).max(b.border.top + b.gutter[0]),
    );
    let child_cb_inside = cb_inside
        || b.styles.position != Position::Static
        || !b.styles.transform.is_identity();
    let child_fixed_inside = fixed_inside || !b.styles.transform.is_identity();
    for child in &b.children {
        if child.box_type == BoxType::None {
            continue;
        }
        match child.styles.position {
            Position::Absolute if !child_cb_inside => continue,
            Position::Fixed if !child_fixed_inside => continue,
            _ => {}
        }
        let cx = child.x + child.visual_dx;
        let cy = child.y + child.visual_dy;
        rect.0 = rect.0.min(cx - child.margin.left);
        rect.1 = rect.1.min(cy - child.margin.top);
        rect.2 = rect.2.max(cx + child.width + child.margin.right);
        rect.3 = rect.3.max(cy + child.height + child.margin.bottom);
        for frag in &child.inline_fragments {
            rect.0 = rect.0.min(cx + frag.x);
            rect.1 = rect.1.min(cy + frag.y);
            rect.2 = rect.2.max(cx + frag.x + frag.w);
            rect.3 = rect.3.max(cy + frag.y + frag.h);
        }
        if child.text.is_some() || child.children.is_empty() {
            continue;
        }
        let (ox, oy) = computed_overflow(child);
        let clip_x = ox != Overflow::Visible;
        let clip_y = oy != Overflow::Visible;
        if clip_x && clip_y {
            continue;
        }
        let sub = overflow_rect(child, child_cb_inside, child_fixed_inside);
        if !clip_x {
            rect.0 = rect.0.min(cx + sub.0);
            rect.2 = rect.2.max(cx + sub.2);
        }
        if !clip_y {
            rect.1 = rect.1.min(cy + sub.1);
            rect.3 = rect.3.max(cy + sub.3);
        }
    }
    rect
}

/// Scroll origin at the physical end side (right / bottom)
/// per axis: overflow toward the opposite side is then the
/// scrollable direction (rtl, vertical-rl, flex reverse /
/// cross-start at the end). Overflow past the origin side
/// itself is not reachable and does not extend the range.
fn scroll_origin_end(b: &LayoutBox) -> (bool, bool) {
    if matches!(b.box_type, BoxType::Flex | BoxType::InlineFlex) {
        let (row, reverse, cross_start_is_end) = flex_axes(b);
        let cross_end = cross_start_is_end ^ b.styles.flex_wrap_reverse;
        if row {
            (reverse, cross_end)
        } else {
            (cross_end, reverse)
        }
    } else if b.styles.writing_mode == WritingMode::HorizontalTb {
        (b.styles.direction_rtl, false)
    } else {
        (b.styles.block_rtl(), b.styles.inline_bottom_to_top())
    }
}

fn update_scroll_extent(b: &mut LayoutBox, content_height: f32) {
    let rect = overflow_rect(b, false, false);
    // Scrollport: padding box minus scrollbar gutters.
    let visible_w = (b.width - b.border.horizontal() - b.gutter[1] - b.gutter[3]).max(0.0);
    let visible_h = (b.height - b.border.vertical() - b.gutter[0] - b.gutter[2]).max(0.0);
    // Relative to the padding box.
    let mut min_x = rect.0 - b.border.left;
    let mut min_y = rect.1 - b.border.top;
    let mut max_x = rect.2 - b.border.left;
    let mut max_y = rect.3 - b.border.top;
    // Content extent the layout function reported can exceed
    // the child margin boxes (line boxes, table rows).
    max_y = max_y.max(b.padding.top + content_height);
    // End padding is added to the direct children's margin
    // boxes (at their layout position, without relative
    // offsets), not to their overflow rect: descendant
    // overflow that already reaches into the padding area
    // does not gain another padding width. Specified padding
    // only: the gutter is scrollport area, not content.
    let mut margin_rect = (
        b.padding.left,
        b.padding.top,
        b.padding.left + b.content_width,
        b.padding.top + b.content_height.max(content_height),
    );
    for child in &b.children {
        if child.box_type == BoxType::None || child.is_out_of_flow() {
            continue;
        }
        margin_rect.0 = margin_rect.0.min(child.x - b.border.left - child.margin.left);
        margin_rect.1 = margin_rect.1.min(child.y - b.border.top - child.margin.top);
        margin_rect.2 = margin_rect
            .2
            .max(child.x - b.border.left + child.width + child.margin.right);
        margin_rect.3 = margin_rect
            .3
            .max(child.y - b.border.top + child.height + child.margin.bottom);
    }
    if margin_rect.2 > b.padding.left + b.content_width + 0.5 {
        max_x = max_x.max(margin_rect.2 + b.padding.right - b.gutter[1]);
    }
    if margin_rect.0 < b.padding.left - 0.5 {
        min_x = min_x.min(margin_rect.0 - (b.padding.left - b.gutter[3]));
    }
    if margin_rect.3 > b.padding.top + b.content_height + 0.5 {
        max_y = max_y.max(margin_rect.3 + b.padding.bottom - b.gutter[2]);
    }
    if margin_rect.1 < b.padding.top - 0.5 {
        min_y = min_y.min(margin_rect.1 - (b.padding.top - b.gutter[0]));
    }
    let (origin_x_end, origin_y_end) = scroll_origin_end(b);
    // Used extent in padding-box coordinates; the scrollport
    // sits at (gutter[3], gutter[0]) with the visible size.
    let (used_min_x, used_max_x) = if origin_x_end {
        (min_x.min(b.gutter[3]), b.gutter[3] + visible_w)
    } else {
        (b.gutter[3], max_x.max(b.gutter[3] + visible_w))
    };
    let (used_min_y, used_max_y) = if origin_y_end {
        (min_y.min(b.gutter[0]), b.gutter[0] + visible_h)
    } else {
        (b.gutter[0], max_y.max(b.gutter[0] + visible_h))
    };
    // Minimum scroll offset (aligning the extent minimum
    // with the scrollport start edge).
    b.scroll_min_x = used_min_x - b.gutter[3];
    b.scroll_min_y = used_min_y - b.gutter[0];
    b.scroll_width = (used_max_x - used_min_x).max(visible_w);
    b.scroll_height = (used_max_y - used_min_y).max(visible_h);
}

/// Estimated scrollable-overflow rect of `b` at a known used
/// border-box size, relative to its border box, before layout.
/// Mirrors `overflow_rect` semantics (descendant margin boxes,
/// per-axis clipping by intermediate scroll containers) with
/// estimated child positions/sizes: block children stack,
/// flex items run along the physical main axis. Specified
/// sizes are respected, so overflow from a descendant of a
/// specified-size box only counts where it actually lands —
/// unlike the max-content extent, which counts it at full
/// intrinsic size wherever it sits. Returns None for shapes
/// the estimate does not model (grid/table/multicol, text or
/// inline runs, floats, wrapping flex, vertical block flow);
/// callers fall back to the intrinsic extent there.
fn estimate_overflow_rect(
    b: &LayoutBox,
    used_w: f32,
    used_h: f32,
    ctx: &Ctx,
    depth: usize,
) -> Option<(f32, f32, f32, f32)> {
    if depth > 24
        || matches!(
            b.box_type,
            BoxType::Grid | BoxType::InlineGrid | BoxType::Table | BoxType::InlineTable
        )
        || b.styles.is_multicol()
        || b.text.is_some()
    {
        return None;
    }
    let side = |arr: &[String; 4], i: usize, basis: f32| -> f32 {
        eval(&arr[i], basis, b.styles.font_size, ctx).unwrap_or(0.0)
    };
    let border = [
        border_estimate(b, [0, 0], ctx) / 2.0,
        border_estimate(b, [1, 1], ctx) / 2.0,
        border_estimate(b, [2, 2], ctx) / 2.0,
        border_estimate(b, [3, 3], ctx) / 2.0,
    ];
    // Percentage padding resolves against the containing
    // inline size, unknown here; the used width is the
    // closest available basis.
    let padding = [
        side(&b.styles.padding, 0, used_w).max(0.0),
        side(&b.styles.padding, 1, used_w).max(0.0),
        side(&b.styles.padding, 2, used_w).max(0.0),
        side(&b.styles.padding, 3, used_w).max(0.0),
    ];
    // A known (overflow:scroll) gutter already sits inside
    // the used size, reducing the content box children lay
    // out in; an auto gutter is what the caller is deciding.
    let (thick_x, thick_y) = scrollbar_thickness(b);
    let vbar_left = if b.styles.is_vertical() {
        b.styles.block_rtl()
    } else {
        b.styles.direction_rtl
    };
    let hbar_top = b.styles.is_vertical() && b.styles.inline_bottom_to_top();
    let content_x = border[3] + padding[3] + if vbar_left { thick_y } else { 0.0 };
    let content_y = border[0] + padding[0] + if hbar_top { thick_x } else { 0.0 };
    let content_w =
        (used_w - border[3] - border[1] - padding[3] - padding[1] - thick_y).max(0.0);
    let content_h =
        (used_h - border[0] - border[2] - padding[0] - padding[2] - thick_x).max(0.0);
    // Start from the content box; the caller unions the
    // scrollport when comparing extents, and end padding is
    // added only when a child margin box actually overflows
    // the content box.
    let mut rect = (
        content_x,
        content_y,
        content_x + content_w,
        content_y + content_h,
    );
    let child_margin = |c: &LayoutBox| -> [f32; 4] {
        [
            eval(&c.styles.margin[0], content_w, c.styles.font_size, ctx).unwrap_or(0.0),
            eval(&c.styles.margin[1], content_w, c.styles.font_size, ctx).unwrap_or(0.0),
            eval(&c.styles.margin[2], content_w, c.styles.font_size, ctx).unwrap_or(0.0),
            eval(&c.styles.margin[3], content_w, c.styles.font_size, ctx).unwrap_or(0.0),
        ]
    };
    // Used border-box size of a child in block flow at the
    // container content width.
    let block_child_size = |c: &LayoutBox| -> (f32, f32) {
        let m = child_margin(c);
        let w = if let Some(dw) = definite_width_value(c, Some(content_w), ctx) {
            dw
        } else if c.is_inline_level()
            || c.styles.float != Float::None
            || is_replaced(c)
            || c.styles.width.as_ref().map(|x| sizing_keyword(x).is_some()).unwrap_or(false)
        {
            let max_c = natural_width(c, ctx);
            let min_c = min_content_width(c, ctx);
            max_c.min(min_c.max(content_w - m[3] - m[1]))
        } else {
            (content_w - m[3] - m[1]).max(0.0)
        };
        let w = clamp_explicit_width(c, w, Some(content_w), ctx);
        let h = definite_height_value(c, Some(content_h), ctx).unwrap_or_else(|| {
            if matches!(c.box_type, BoxType::Flex | BoxType::InlineFlex) && !c.styles.flex_wrap {
                // Auto height from item used sizes: the
                // intrinsic height counts a flex-shrink:0
                // item's overflowing content at full size,
                // but the used main/cross size does not grow
                // to fit it.
                let (row, _, _) = flex_axes(c);
                let inner_w = (w - extras_estimate_w(c, ctx)).max(0.0);
                let mut total = 0.0f32;
                let mut count = 0usize;
                for item in c
                    .children
                    .iter()
                    .filter(|i| !i.is_out_of_flow() && !is_whitespace_text(i) && i.text.is_none())
                {
                    let iw = definite_width_value(item, Some(inner_w), ctx)
                        .unwrap_or_else(|| {
                            if row {
                                flex_item_width_contribution(item, c, None, false, ctx)
                            } else {
                                flex_item_cross_width(item, c, Some(inner_w), ctx)
                            }
                        });
                    let ih = definite_height_value(item, None, ctx)
                        .unwrap_or_else(|| natural_height(item, iw, ctx))
                        + margin_estimate_v(item, ctx);
                    total = if row { total.max(ih) } else { total + ih };
                    count += 1;
                }
                if !row && count > 1 {
                    total += gap_value(&c.styles.row_gap, c, 0.0, ctx) * (count - 1) as f32;
                }
                total + extras_estimate_h(c, ctx)
            } else {
                natural_height(c, w, ctx)
            }
        });
        let h = clamp_explicit_height(c, h, Some(content_h), w, ctx);
        (w, h)
    };
    let place = |rect: &mut (f32, f32, f32, f32),
                     c: &LayoutBox,
                     x: f32,
                     y: f32,
                     w: f32,
                     h: f32|
     -> Option<()> {
        let m = child_margin(c);
        rect.0 = rect.0.min(x - m[3]);
        rect.1 = rect.1.min(y - m[0]);
        rect.2 = rect.2.max(x + w + m[1]);
        rect.3 = rect.3.max(y + h + m[2]);
        if c.text.is_none() && !c.children.is_empty() {
            let (ox, oy) = computed_overflow(c);
            if ox == Overflow::Visible || oy == Overflow::Visible {
                let sub = estimate_overflow_rect(c, w, h, ctx, depth + 1)?;
                if ox == Overflow::Visible {
                    rect.0 = rect.0.min(x + sub.0);
                    rect.2 = rect.2.max(x + sub.2);
                }
                if oy == Overflow::Visible {
                    rect.1 = rect.1.min(y + sub.1);
                    rect.3 = rect.3.max(y + sub.3);
                }
            }
        }
        Some(())
    };
    let children: Vec<&LayoutBox> = b
        .children
        .iter()
        .filter(|c| c.box_type != BoxType::None)
        .collect();
    for c in &children {
        if c.styles.float != Float::None {
            return None;
        }
        if c.is_out_of_flow()
            && (b.styles.position != Position::Static || !b.styles.transform.is_identity())
        {
            return None;
        }
    }
    let in_flow: Vec<&LayoutBox> = children
        .into_iter()
        .filter(|c| !c.is_out_of_flow() && !is_whitespace_text(c))
        .collect();
    if matches!(b.box_type, BoxType::Flex | BoxType::InlineFlex) {
        if b.styles.flex_wrap {
            return None;
        }
        let (row, reverse, cross_start_is_end) = flex_axes(b);
        let main_gap = if row {
            gap_value(&b.styles.column_gap, b, content_w, ctx)
        } else {
            gap_value(&b.styles.row_gap, b, content_h, ctx)
        };
        let mut cursor = if row {
            if reverse { content_x + content_w } else { content_x }
        } else if reverse {
            content_y + content_h
        } else {
            content_y
        };
        for (i, c) in in_flow.iter().enumerate() {
            if c.text.is_some() {
                return None;
            }
            let m = child_margin(c);
            let (w, h) = if row {
                let mut w = definite_width_value(c, Some(content_w), ctx)
                    .unwrap_or_else(|| flex_item_width_contribution(c, b, Some(content_h), false, ctx));
                if w + m[3] + m[1] > content_w && c.styles.flex_shrink > 0.0 {
                    w = (content_w - m[3] - m[1]).max(min_content_width(c, ctx));
                }
                let w = clamp_explicit_width(c, w, Some(content_w), ctx);
                let align = resolve_align(
                    c,
                    c.styles.align_self.unwrap_or(b.styles.align_items),
                    true,
                );
                let h = if align == Align::Stretch && c.styles.height.is_none() {
                    (content_h - m[0] - m[2]).max(0.0)
                } else {
                    definite_height_value(c, Some(content_h), ctx)
                        .unwrap_or_else(|| natural_height(c, w, ctx))
                };
                (w, clamp_explicit_height(c, h, Some(content_h), w, ctx))
            } else {
                let align = resolve_align(
                    c,
                    c.styles.align_self.unwrap_or(b.styles.align_items),
                    false,
                );
                let w = if let Some(dw) = definite_width_value(c, Some(content_w), ctx) {
                    dw
                } else if align == Align::Stretch {
                    (content_w - m[3] - m[1]).max(0.0)
                } else {
                    flex_item_cross_width(c, b, Some(content_w), ctx)
                };
                let w = clamp_explicit_width(c, w, Some(content_w), ctx);
                let h = definite_height_value(c, Some(content_h), ctx)
                    .unwrap_or_else(|| natural_height(c, w, ctx));
                (w, clamp_explicit_height(c, h, Some(content_h), w, ctx))
            };
            let gap = if i == 0 { 0.0 } else { main_gap };
            let (x, y) = if row {
                let x = if reverse {
                    cursor - gap - m[1] - w
                } else {
                    cursor + gap + m[3]
                };
                cursor = if reverse { x - m[3] } else { x + w + m[1] };
                let y = if cross_start_is_end {
                    content_y + content_h - m[2] - h
                } else {
                    content_y + m[0]
                };
                (x, y)
            } else {
                let y = if reverse {
                    cursor - gap - m[2] - h
                } else {
                    cursor + gap + m[0]
                };
                cursor = if reverse { y - m[0] } else { y + h + m[2] };
                let x = if cross_start_is_end {
                    content_x + content_w - m[1] - w
                } else {
                    content_x + m[3]
                };
                (x, y)
            };
            place(&mut rect, c, x, y, w, h)?;
        }
        return Some(rect);
    }
    if b.styles.is_vertical() {
        // Vertical block flow: children stack along the
        // horizontal block axis (right-to-left in vertical-rl),
        // filling the vertical inline size.
        let block_rtl = b.styles.block_rtl();
        let mut cursor_x = if block_rtl {
            content_x + content_w
        } else {
            content_x
        };
        for c in in_flow {
            if c.text.is_some() || c.is_inline_level() {
                return None;
            }
            let m = child_margin(c);
            let w = definite_width_value(c, Some(content_h), ctx)
                .unwrap_or_else(|| natural_width(c, ctx));
            let w = clamp_explicit_width(c, w, Some(content_h), ctx);
            let h = if let Some(dh) = definite_height_value(c, Some(content_w), ctx) {
                dh
            } else if is_replaced(c)
                || c.styles.height.as_ref().map(|x| sizing_keyword(x).is_some()).unwrap_or(false)
            {
                natural_height(c, w, ctx)
            } else {
                (content_h - m[0] - m[2]).max(0.0)
            };
            let h = clamp_explicit_height(c, h, Some(content_w), w, ctx);
            let x = if block_rtl {
                cursor_x - m[1] - w
            } else {
                cursor_x + m[3]
            };
            let y = if b.styles.inline_bottom_to_top() && h + m[0] + m[2] < content_h {
                content_y + content_h - m[2] - h
            } else {
                content_y + m[0]
            };
            place(&mut rect, c, x, y, w, h)?;
            cursor_x = if block_rtl { x - m[3] } else { x + w + m[1] };
        }
        return Some(rect);
    }
    let mut cursor_y = content_y;
    for c in in_flow {
        if c.text.is_some() || c.is_inline_level() {
            return None;
        }
        let m = child_margin(c);
        let (w, h) = block_child_size(c);
        let x = if b.styles.direction_rtl && w + m[3] + m[1] < content_w {
            content_x + content_w - m[1] - w
        } else {
            content_x + m[3]
        };
        let y = cursor_y + m[0];
        place(&mut rect, c, x, y, w, h)?;
        cursor_y = y + h + m[2];
    }
    Some(rect)
}

fn calculate_layout(
    b: &mut LayoutBox,
    containing: &Dimensions,
    ctx: &Ctx,
    abs_cb: AbsCb,
    abs_pos: (f32, f32),
    inherited_floats: &[FloatBox],
) {
    if b.box_type == BoxType::None {
        b.width = 0.0;
        b.height = 0.0;
        return;
    }
    resolve_edges(b, containing.width, ctx);
    // Scroll extents are recomputed by this layout; a tree
    // reused across a script resize must not keep the wider
    // extent from the previous size.
    b.scroll_width = 0.0;
    b.scroll_height = 0.0;
    b.gutter = [0.0; 4];

    // Relative/sticky offset (visual; flow position kept by parent).
    let mut rel_dx = 0.0f32;
    let mut rel_dy = 0.0f32;
    if matches!(b.styles.position, Position::Relative | Position::Sticky) {
        // left+right both specified: right is ignored in LTR,
        // left in RTL (direction of the containing block,
        // approximated by the box's own inherited direction).
        let left_first = !b.styles.direction_rtl;
        let (first, second, sign) = if left_first {
            (&b.styles.left, &b.styles.right, 1.0)
        } else {
            (&b.styles.right, &b.styles.left, -1.0)
        };
        if let Some(v) = first {
            rel_dx = sign * eval(v, containing.width, b.styles.font_size, ctx).unwrap_or(0.0);
        } else if let Some(v) = second {
            rel_dx = -sign * eval(v, containing.width, b.styles.font_size, ctx).unwrap_or(0.0);
        }
        // Percentage top/bottom against an indefinite containing
        // height compute to auto, so the other offset applies.
        let pct_auto = |v: &String| v.contains('%') && containing.height.is_none();
        if let Some(t) = b.styles.top.as_ref().filter(|t| !pct_auto(t)) {
            rel_dy = eval(t, containing.height.unwrap_or(0.0), b.styles.font_size, ctx).unwrap_or(0.0);
        } else if let Some(bot) = b.styles.bottom.as_ref().filter(|t| !pct_auto(t)) {
            rel_dy = -eval(bot, containing.height.unwrap_or(0.0), b.styles.font_size, ctx).unwrap_or(0.0);
        }
    }
    b.visual_dx = rel_dx;
    b.visual_dy = rel_dy;
    let abs_pos = (abs_pos.0 + rel_dx, abs_pos.1 + rel_dy);

    // Width.
    let shrink = containing.shrink
        || (b.styles.is_vertical()
            && b.tag != "html"
            && matches!(
                b.box_type,
                BoxType::Block | BoxType::InlineBlock | BoxType::Flex
                    | BoxType::InlineFlex | BoxType::Grid | BoxType::InlineGrid
            ))
        || b.is_out_of_flow()
        || b.styles.float != Float::None
        || matches!(b.box_type, BoxType::InlineBlock | BoxType::InlineFlex | BoxType::InlineGrid | BoxType::InlineTable)
        || b.control.is_some()
        || b.svg.is_some()
        || b.image.is_some()
        || matches!(b.tag.as_str(), "img" | "canvas" | "video" | "iframe" | "math");
    // Definite height known before width (aspect transfer and
    // intrinsic sizing of flex containers depend on it).
    let spec_height = containing
        .forced_height
        .or_else(|| specified_height(b, containing, ctx));
    // Direct children's percentage margin/padding basis is
    // this box's content inline size. In a vertical writing
    // mode that is the content height, which for an auto
    // height is determined by the content itself: a
    // vertical-rl block's auto height encompasses its
    // children, and percentage padding resolves against
    // that used height, not against the width and not as
    // zero (percentage-padding-003/004). Estimate the used
    // content height before width determination so both
    // intrinsic sizing (which reads pct_inline_basis) and
    // the children's own layout resolve against it. Only
    // when a child actually has percentage margin/padding,
    // so ordinary vertical layout is untouched.
    if b.styles.is_vertical() {
        let basis = match spec_height {
            Some(h) => Some((h - extras_h(b)).max(0.0)),
            None if b.children.iter().any(|c| {
                !c.is_out_of_flow()
                    && c.box_type != BoxType::None
                    && c.styles
                        .padding
                        .iter()
                        .chain(c.styles.margin.iter())
                        .any(|v| v.contains('%'))
            }) =>
            {
                let avail_w = specified_width(b, containing.width, ctx)
                    .unwrap_or(0.0);
                Some(
                    (natural_height_raw(b, avail_w, ctx)
                        - extras_estimate_h(b, ctx))
                    .max(0.0),
                )
            }
            None => None,
        };
        if let Some(basis) = basis {
            for child in b.children.iter_mut() {
                if !child.is_out_of_flow() {
                    child.pct_inline_basis = Some(basis);
                }
            }
        }
    }
    let width_keyword = b.styles.width.as_ref().and_then(|w| sizing_keyword(w));
    let mut width = if let Some(forced) = containing.forced_width {
        forced
    } else if let Some(kw) = &width_keyword {
        // Intrinsic sizing keywords. The containing height basis
        // lets percentage-height descendants transfer through
        // aspect ratios into the contribution.
        let hb = containing.height;
        match kw {
            SizingKw::MaxContent => natural_width_hb(b, hb, spec_height, ctx),
            SizingKw::MinContent => min_content_width_hb(b, hb, spec_height, ctx),
            SizingKw::FitContent(limit) => {
                let max_c = natural_width_hb(b, hb, spec_height, ctx);
                let min_c = min_content_width_hb(b, hb, spec_height, ctx);
                let avail = match limit {
                    Some(l) => eval(l, containing.width, b.styles.font_size, ctx)
                        .map(|v| {
                            if b.styles.box_sizing_border { v } else { v + extras_w(b) }
                        })
                        .unwrap_or(containing.width),
                    None => containing.width - b.margin.horizontal(),
                };
                max_c.min(min_c.max(avail))
            }
            SizingKw::Stretch(limit) => {
                let lim = match limit {
                    Some(l) => eval(l, containing.width, b.styles.font_size, ctx)
                        .unwrap_or(containing.width),
                    None => containing.width,
                };
                (lim - b.margin.horizontal()).max(0.0)
            }
        }
    } else if let Some(spec) = specified_width(b, containing.width, ctx) {
        spec
    } else if is_table_box(b) {
        // A table with auto width is fit-content (shrink-to-fit
        // capped by the available width; columns then shrink
        // in layout_table), never the full containing width.
        // table-layout:fixed may overflow its container.
        if b.styles.table_layout_fixed {
            natural_width(b, ctx) + extras_w(b)
        } else {
            let max_c = natural_width(b, ctx) + extras_w(b);
            let min_c = table_min_width(b, ctx) + extras_w(b);
            max_c.min(min_c.max(containing.width - b.margin.horizontal()))
        }
    } else if b.text.is_some() {
        natural_width(b, ctx)
    } else if shrink {
        // Shrink-to-fit: min(max(min-content, available),
        // max-content). Available may be zero or negative;
        // the min-content floor still applies.
        let max_c = natural_width_hb(b, containing.height, spec_height, ctx);
        let min_c = min_content_width_hb(b, containing.height, spec_height, ctx);
        let fit = max_c.max(min_c).min(min_c.max(containing.width - b.margin.horizontal()));
        if ratio_only_replaced(b, ctx) && b.styles.width.is_none() {
            // Default sizing: a ratio-only replaced box fits
            // into the containing block.
            fit.min((containing.width - b.margin.horizontal()).max(0.0))
        } else {
            fit
        }
    } else {
        containing.width - b.margin.horizontal()
    };
    // Aspect-ratio transfer: definite height + auto width in a
    // shrink-to-fit (or replaced/inline-level) context sizes the
    // width through the ratio instead of the natural width.
    if containing.forced_width.is_none()
        && width_keyword.is_none()
        && b.styles.width.is_none()
        && (shrink || b.is_inline_level())
    {
        if let Some(h) = spec_height {
            if let Some(w) = width_from_height(b, h, ctx) {
                width = w;
            }
        }
    }
    // Replaced-element natural size for img with auto width and
    // no definite height to transfer from. A specified height
    // with no intrinsic ratio does not shrink the width to the
    // containing block either: the intrinsic (or default
    // object) width stands and may overflow.
    if (b.tag == "img" || b.image.is_some())
        && (spec_height.is_none() || intrinsic_ratio(b, ctx).is_none())
    {
        if b.styles.width.is_none() && containing.forced_width.is_none() {
            let intrinsic_w = b.image.as_ref()
                .map(|img| img_intrinsic_width(img))
                .or_else(|| b.attr("width")
                    .and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok()));
            if let Some(iw) = intrinsic_w {
                // Replaced auto width is the intrinsic width;
                // it may overflow the containing block. The
                // ratio-only case is the exception: default
                // sizing fits it into the containing block.
                width = iw + extras_w(b);
                let ratio_only = b.image.as_ref().map(|img| {
                    img.intrinsic_width.is_none()
                        && img.intrinsic_height.is_none()
                        && img.intrinsic_ratio.is_some()
                }).unwrap_or(false);
                if ratio_only && width > containing.width
                    && containing.width > 0.0
                {
                    width = containing.width;
                }
            }
        }
    }
    // CSS2 10.4 constraint violation: a box with an intrinsic
    // ratio (replaced element or aspect-ratio) whose width and
    // height are not both specified/forced resolves min/max
    // violations through the ratio — e.g. max-height shrinks
    // the width too, min-height grows it. Defer both clamps to
    // the joint resolution below, once the tentative height is
    // known.
    let ratio_constraint = intrinsic_ratio(b, ctx).filter(|_| {
        containing.forced_width.is_none()
            && containing.forced_height.is_none()
            && width_keyword.is_none()
            && !(b.styles.width.is_some() && b.styles.height.is_some())
            && !is_table_box(b)
            // A block-fill auto width is definite: min-height
            // grows the height only, it does not widen the box.
            && (shrink || b.is_inline_level() || b.styles.width.is_some())
    });
    if ratio_constraint.is_none() {
        width = clamp_width(b, width, containing.width, ctx);
    }
    if is_table_box(b) && !b.styles.table_layout_fixed {
        // A table's min-content width wins over max-width.
        width = width.max(table_min_width(b, ctx) + extras_w(b));
    }
    if width < extras_w(b) {
        width = extras_w(b);
    }
    b.width = width;
    b.content_width = (width - extras_w(b)).max(0.0);
    // Definite used width: forced, specified (non-keyword),
    // or block-fill auto width. Shrink-to-fit / intrinsic
    // keyword widths are indefinite for percentage gaps.
    b.width_definite = containing.forced_width.is_some()
        || (width_keyword.is_none()
            && (b.styles.width.is_some() || (!shrink && !is_table_box(b))));

    // Definite height, if any.
    let mut definite_height = spec_height;
    if definite_height.is_none() {
        if let Some(kw) = b.styles.height.as_ref().and_then(|h| sizing_keyword(h)) {
            definite_height = Some(match kw {
                // Block-axis intrinsic sizes are the content
                // height at the used width.
                SizingKw::MaxContent | SizingKw::MinContent => {
                    natural_height_raw(b, b.width, ctx)
                }
                SizingKw::FitContent(limit) => {
                    let content_h = natural_height_raw(b, b.width, ctx);
                    let avail = match limit {
                        Some(l) => eval(
                            &l,
                            containing.height.unwrap_or(0.0),
                            b.styles.font_size,
                            ctx,
                        )
                        .map(|v| {
                            if b.styles.box_sizing_border { v } else { v + extras_h(b) }
                        })
                        .unwrap_or(content_h),
                        None => containing
                            .height
                            .map(|h| h - b.margin.vertical())
                            .unwrap_or(content_h),
                    };
                    content_h.min(avail.max(extras_h(b)))
                }
                SizingKw::Stretch(limit) => {
                    let lim = match limit {
                        Some(l) => eval(
                            &l,
                            containing.height.unwrap_or(0.0),
                            b.styles.font_size,
                            ctx,
                        ),
                        None => containing.height,
                    };
                    match lim {
                        Some(v) => (v - b.margin.vertical()).max(0.0),
                        None => natural_height_raw(b, b.width, ctx),
                    }
                }
            });
        }
    }
    if definite_height.is_none() {
        // Ratio transfer from the used width (explicit
        // aspect-ratio or a replaced element's intrinsic ratio).
        // Only when the width is definite in the spec sense:
        // specified, forced, keyword, shrink-to-fit, or a
        // replaced/inline-level box. A plain block with auto
        // width and an aspect ratio also transfers (its width
        // is the containing width).
        if intrinsic_ratio(b, ctx).is_some() {
            definite_height = height_from_width(b, b.width, ctx);
        }
    }
    if definite_height.is_none()
        && (b.tag == "img" || b.image.is_some())
        && b.styles.height.is_none()
    {
        // Intrinsic height when the width did not transfer
        // (no ratio known): decoded image, else height attr.
        definite_height = b.image.as_ref()
            .map(|img| img_intrinsic_height(img) + extras_h(b))
            .or_else(|| b.attr("height")
                .and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok())
                .map(|h| h + extras_h(b)));
        // But if CSS/forced width sized the box and a ratio
        // exists, height_from_width above already handled it;
        // reaching here with a specified width and no ratio
        // means the intrinsic height stands.
    }
    if definite_height.is_none()
        && matches!(b.tag.as_str(), "canvas" | "video" | "iframe" | "embed" | "object")
        && !object_fallback(b)
    {
        definite_height = Some(
            b.attr("height").and_then(|h| h.parse().ok()).unwrap_or(150.0) + extras_h(b),
        );
    }

    // A definite height is clamped by min/max-height before
    // children lay out, so percentage-height descendants resolve
    // against the used height (CSS2 10.7), not the specified one.
    if let Some(h) = definite_height {
        let clamped = clamp_height(b, h, containing, ctx);
        definite_height = Some(clamped);
        // Transferred size: if min/max-height clamped the
        // ratio-derived height of a replaced / aspect-ratio
        // shrink-to-fit box, re-derive the width through the
        // ratio (img max-height, aspect item min-height).
        if (clamped - h).abs() > 0.01
            && containing.forced_width.is_none()
            && (is_replaced(b) || b.styles.aspect_ratio.is_some())
            && (shrink || b.is_inline_level())
            && (b.styles.height.is_none()
                || b.styles.height.as_ref().map(|x| sizing_keyword(x).is_some()).unwrap_or(false))
            && (b.styles.width.is_none()
                || b.styles.width.as_ref().map(|x| sizing_keyword(x).is_some()).unwrap_or(false))
        {
            if let Some(w2) = width_from_height(b, clamped, ctx) {
                let w2 = if is_replaced(b) {
                    w2
                } else {
                    w2.max(min_content_width(b, ctx))
                };
                width = clamp_width(b, w2, containing.width, ctx).max(extras_w(b));
                b.width = width;
                b.content_width = (width - extras_w(b)).max(0.0);
                if let Some(h2) = height_from_width(b, width, ctx) {
                    definite_height = Some(clamp_height(b, h2, containing, ctx));
                }
            }
        }
    }
    // Joint min/max resolution through the intrinsic ratio
    // (see ratio_constraint above). Works in content-box sizes,
    // which is what the ratio relates. One-sided violation
    // re-derives the other dimension; both sides violating in
    // the same direction scale by the more restrictive factor;
    // opposite directions (min-width with max-height, say)
    // break the ratio, per the CSS2 10.4 table.
    if let (Some(ratio), Some(h)) = (ratio_constraint, definite_height) {
        let ew = extras_w(b);
        let eh = extras_h(b);
        let mut cw = (b.width - ew).max(0.0);
        let mut ch = (h - eh).max(0.0);
        // The height clamp above already ran; recover the
        // tentative height from the ratio when width was the
        // specified/auto-derived dimension and height auto, or
        // from the specified height otherwise, so a clamp that
        // already bit is visible to the loop.
        if b.styles.height.is_none() {
            ch = if ratio > 0.0 { cw / ratio } else { ch };
        } else if let Some(sh) = spec_height {
            ch = (sh - eh).max(0.0);
        }
        for _ in 0..4 {
            let cw2 = (clamp_width(b, cw + ew, containing.width, ctx) - ew).max(0.0);
            let ch2 = (clamp_height(b, ch + eh, containing, ctx) - eh).max(0.0);
            let w_viol = (cw2 - cw).abs() > 0.01;
            let h_viol = (ch2 - ch).abs() > 0.01;
            if !w_viol && !h_viol {
                break;
            }
            if w_viol && !h_viol {
                cw = cw2;
                ch = cw / ratio;
            } else if h_viol && !w_viol {
                ch = ch2;
                cw = ch * ratio;
            } else if (cw2 > cw) == (ch2 > ch) {
                // Both grow (min) or both shrink (max): scale
                // by the factor that satisfies both.
                let fw = if cw > 0.01 { cw2 / cw } else { 1.0 };
                let fh = if ch > 0.01 { ch2 / ch } else { 1.0 };
                let s = if cw2 > cw { fw.max(fh) } else { fw.min(fh) };
                if cw <= 0.01 || ch <= 0.01 {
                    cw = cw2.max(ch2 * ratio);
                    ch = cw / ratio;
                } else {
                    cw *= s;
                    ch *= s;
                }
            } else {
                cw = cw2;
                ch = ch2;
                break;
            }
        }
        b.width = cw + ew;
        b.content_width = cw;
        definite_height = Some(ch + eh);
    } else if ratio_constraint.is_some() {
        // No tentative height to resolve through: the deferred
        // width clamp still applies on its own.
        b.width = clamp_width(b, b.width, containing.width, ctx).max(extras_w(b));
        b.content_width = (b.width - extras_w(b)).max(0.0);
    }
    // Classic scrollbar gutters: reserved inside the padding
    // box, reducing the content box (specified/forced/
    // block-fill sizes stay, auto shrink-to-fit width and
    // auto height grow by the gutter). overflow:scroll
    // always reserves; overflow:auto reserves when the
    // estimated content extent overflows the definite size
    // (iterating, since one bar can trigger the other).
    // The gutter is folded into `padding` so every content
    // origin/size computation accounts for it; `gutter`
    // records it separately for extent/paint math.
    b.gutter = [0.0; 4];
    {
        let (mut gutter_x, mut gutter_y) = scrollbar_thickness(b);
        let (computed_x, computed_y) = computed_overflow(b);
        let eligible = gutter_x > 0.0 || gutter_y > 0.0
            || ((computed_x == Overflow::Auto || computed_y == Overflow::Auto)
                && !is_table_box(b)
                && b.box_type != BoxType::Inline
                && b.image.is_none()
                && b.control.is_none()
                && b.svg.is_none()
                && b.text.is_none());
        if eligible && (computed_x == Overflow::Auto || computed_y == Overflow::Auto) {
            // Definite content sizes the content must fit.
            let cap_w = if b.width_definite || b.styles.max_width.is_some() {
                Some(b.content_width)
            } else {
                None
            };
            let cap_h = definite_height
                .map(|h| (h - extras_h(b)).max(0.0))
                .or_else(|| {
                    b.styles.max_height.as_ref().and_then(|raw| {
                        if sizing_keyword(raw).is_some() || raw.contains('%') {
                            None
                        } else {
                            eval(raw, 0.0, b.styles.font_size, ctx).map(|v| {
                                if b.styles.box_sizing_border {
                                    (v - extras_h(b)).max(0.0)
                                } else {
                                    v
                                }
                            })
                        }
                    })
                });
            // Position-aware overflow estimate at the used
            // size, when the shape is modelled; the intrinsic
            // extent below is the fallback. The intrinsic
            // extent counts descendant overflow at full
            // max-content size even when it lands inside the
            // box (flexbox-overflow-padding), reserving bars
            // that should not exist.
            let est_h = definite_height
                .or_else(|| cap_h.map(|c| c + extras_h(b)))
                .unwrap_or_else(|| natural_height(b, b.width, ctx));
            let est_rect = estimate_overflow_rect(b, b.width, est_h, ctx, 0).map(|mut r| {
                // End padding added to overflowing direct
                // children's margin boxes, as in
                // update_scroll_extent.
                let content_right = b.border.left + b.padding.left + b.content_width;
                let content_bottom = b.border.top + b.padding.top
                    + (est_h - extras_h(b)).max(0.0);
                if r.2 > content_right + 0.5 {
                    r.2 += b.padding.right;
                }
                if r.0 < b.border.left + b.padding.left - 0.5 {
                    r.0 -= b.padding.left;
                }
                if r.3 > content_bottom + 0.5 {
                    r.3 += b.padding.bottom;
                }
                if r.1 < b.border.top + b.padding.top - 0.5 {
                    r.1 -= b.padding.top;
                }
                r
            });
            let (origin_x_end, origin_y_end) = scroll_origin_end(b);
            for _ in 0..3 {
                let mut changed = false;
                if computed_y == Overflow::Auto && gutter_y == 0.0 {
                    if let Some(cap) = cap_h {
                        // The position-aware estimate vetoes
                        // intrinsic false positives; it does
                        // not add bars the intrinsic extent
                        // missed (flex item cross overflow
                        // paints its bar over the content in
                        // the reference rendering).
                        let intrinsic_over = natural_height_raw(b, b.width, ctx)
                            - extras_estimate_h(b, ctx)
                            > cap - gutter_x + 1.0;
                        let over = intrinsic_over
                            && match est_rect {
                                Some(r) => {
                                    // Scrollport: padding box
                                    // minus the horizontal gutter.
                                    let port_h = cap + b.padding.vertical();
                                    let visible = port_h - gutter_x;
                                    let extent = if origin_y_end {
                                        (b.border.top + port_h)
                                            - r.1.min(b.border.top + gutter_x)
                                    } else {
                                        r.3.max(b.border.top + visible) - b.border.top
                                    };
                                    extent > visible + 1.0
                                }
                                None => true,
                            };
                        if over {
                            gutter_y = 10.0;
                            changed = true;
                        }
                    }
                }
                if computed_x == Overflow::Auto && gutter_x == 0.0 {
                    if let Some(cap) = cap_w {
                        let intrinsic_over = natural_width_content_raw(b, None, None, ctx)
                            - extras_estimate_w(b, ctx)
                            > cap - gutter_y + 1.0;
                        let over = intrinsic_over
                            && match est_rect {
                                Some(r) => {
                                    let port_w = cap + b.padding.horizontal();
                                    let visible = port_w - gutter_y;
                                    let extent = if origin_x_end {
                                        (b.border.left + port_w)
                                            - r.0.min(b.border.left + gutter_y)
                                    } else {
                                        r.2.max(b.border.left + visible) - b.border.left
                                    };
                                    extent > visible + 1.0
                                }
                                None => true,
                            };
                        if over {
                            gutter_x = 10.0;
                            changed = true;
                        }
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        if gutter_x > 0.0 || gutter_y > 0.0 {
            let vertical = b.styles.is_vertical();
            let vbar_left = if vertical {
                b.styles.block_rtl()
            } else {
                b.styles.direction_rtl
            };
            let hbar_top = vertical && b.styles.inline_bottom_to_top();
            if gutter_y > 0.0 {
                if vbar_left {
                    b.gutter[3] = gutter_y;
                    b.padding.left += gutter_y;
                } else {
                    b.gutter[1] = gutter_y;
                    b.padding.right += gutter_y;
                }
                b.content_width = (b.width - extras_w(b)).max(0.0);
            }
            if gutter_x > 0.0 {
                if hbar_top {
                    b.gutter[0] = gutter_x;
                    b.padding.top += gutter_x;
                } else {
                    b.gutter[2] = gutter_x;
                    b.padding.bottom += gutter_x;
                }
            }
        }
    }
    // Height definite for percentage descendants: a forced
    // height flagged indefinite (flex-basis:content, shrink
    // by container max-height, ...) does not count.
    let child_definite_height = if containing.indefinite_height {
        None
    } else {
        definite_height
    };

    // Containing block for absolute descendants: this box's padding
    // box if positioned/transformed, else inherited.
    let positioned = b.styles.position != Position::Static || !b.styles.transform.is_identity();
    let child_abs_cb = if positioned {
        AbsCb {
            x: abs_pos.0 + b.border.left,
            y: abs_pos.1 + b.border.top,
            width: (b.width - b.border.horizontal()).max(0.0),
            height: definite_height
                .map(|h| (h - b.border.vertical()).max(0.0))
                .unwrap_or(0.0),
            rtl: b.styles.direction_rtl,
        }
    } else {
        abs_cb
    };

    // Direct children's percentage margin/padding basis is
    // this box's content inline size.
    {
        let inline_basis = if b.styles.is_vertical() {
            definite_height.map(|h| (h - extras_h(b)).max(0.0))
        } else {
            Some(b.content_width)
        };
        if inline_basis.is_some() {
            for child in b.children.iter_mut() {
                if !child.is_out_of_flow() {
                    child.pct_inline_basis = inline_basis;
                }
            }
        }
    }
    let mut content_height = if b.text.is_some() {
        b.styles.line_height(ctx)
    } else if b.control.is_some() && b.tag != "button" {
        control_content_height(b, ctx)
    } else if b.svg.is_some()
        || (b.image.is_some() && b.children.is_empty())
        || matches!(b.tag.as_str(), "img" | "canvas" | "video" | "iframe")
    {
        definite_height.map(|h| (h - extras_h(b)).max(0.0)).unwrap_or(0.0)
    } else if is_math_tag(&b.tag)
        && !matches!(b.box_type, BoxType::Flex | BoxType::InlineFlex | BoxType::Grid | BoxType::InlineGrid)
    {
        layout_math(b, child_definite_height, ctx, child_abs_cb, abs_pos)
    } else {
        match b.box_type {
            BoxType::Flex | BoxType::InlineFlex => {
                layout_flex(b, definite_height, containing.indefinite_height, ctx, child_abs_cb, abs_pos)
            }
            BoxType::Grid | BoxType::InlineGrid => {
                layout_grid(b, child_definite_height, ctx, child_abs_cb, abs_pos)
            }
            BoxType::Table | BoxType::InlineTable => layout_table(b, child_definite_height, ctx, child_abs_cb, abs_pos),
            _ if b.styles.is_multicol() && !b.styles.is_vertical() => {
                layout_multicol(b, child_definite_height, ctx, child_abs_cb, abs_pos)
            }
            _ if b.styles.is_vertical()
                && matches!(b.box_type, BoxType::Block | BoxType::InlineBlock) =>
            {
                layout_vertical_block(b, child_definite_height, ctx, child_abs_cb, abs_pos)
            }
            _ => layout_block_children(b, child_definite_height, ctx, child_abs_cb, abs_pos, inherited_floats, containing.height),
        }
    };

    let mut height = definite_height.unwrap_or(content_height + extras_h(b));
    if is_table_box(b) {
        // Table height is a minimum: rows may grow it.
        height = height.max(content_height + extras_h(b));
    }
    if b.inline_decorated && definite_height.is_none() {
        // Inline box height is the font content height (plus
        // padding/border), independent of line-height; empty
        // fragments have no content height. Taller atomic
        // children still count. A truly childless decorated
        // inline (e.g. the trailing fragment of a block-split
        // inline carrying only its end border/margin) still
        // has the font content height, so its border paints
        // and its line box is that tall.
        let mut content = if b.children.is_empty() {
            b.styles.font_size
        } else {
            0.0
        };
        for child in &b.children {
            if child.box_type == BoxType::None || child.is_out_of_flow() {
                continue;
            }
            if child.text.is_some() {
                if !is_whitespace_text(child) {
                    content = content.max(b.styles.font_size);
                }
            } else {
                content = content.max(child.height + child.margin.vertical());
            }
        }
        // A decorated inline that is not fragmented (pre/
        // nowrap text, forced breaks) can still span several
        // line boxes: its border box then covers the first
        // line's content top to the last line's content
        // bottom, not one font-size. Collapsing it to one
        // line made the containing inline-block one line tall
        // while the text painted over several
        // (negative-margin-inline-005/006 references).
        let lh = b.styles.line_height(ctx);
        if content_height > lh * 1.5 {
            content = content.max(content_height - lh + b.styles.font_size);
        }
        height = content + extras_h(b);
        // Children were laid out in a line box of the full
        // line-height; shift text content up so its baseline
        // sits at the content-box top + ascent.
        let atomic_tall = b.children.iter().any(|c| {
            c.text.is_none()
                && c.box_type != BoxType::None
                && !c.is_out_of_flow()
                && c.height > b.styles.font_size * 1.5
        });
        if !atomic_tall {
            if let Some(base) = first_baseline(b, ctx) {
                let desired = b.border.top + b.padding.top
                    + b.styles.font_size * font_ascent_factor(&b.styles);
                let shift = desired - base;
                if shift.abs() > 0.01 {
                    for child in &mut b.children {
                        child.y += shift;
                        // An abspos child's static position was
                        // recorded in the line-box coordinates
                        // the in-flow content was laid out in;
                        // it must shift with that content or
                        // place_abspos_child puts it back at
                        // the unshifted line top relative to
                        // the content-height border box
                        // (static-inside-inline-003).
                        if child.is_out_of_flow() {
                            if let Some((sx, sy)) = child.static_pos {
                                child.static_pos = Some((sx, sy + shift));
                            }
                        }
                    }
                }
            }
        }
    }
    height = clamp_height(b, height, containing, ctx);
    // A max-height-clamped auto height is definite for
    // percentage-height descendants: re-layout block children
    // against the clamped height (scroll-outer max-height
    // with a height:100% scroll-inner).
    if definite_height.is_none()
        && content_height + extras_h(b) > height + 0.5
        && matches!(b.box_type, BoxType::Block | BoxType::InlineBlock)
        && !b.styles.is_multicol()
        && !b.styles.is_vertical()
        && b.text.is_none()
        && subtree_has_percent_height(b)
    {
        b.scroll_width = 0.0;
        let ch = layout_block_children(
            b, Some(height), ctx, child_abs_cb, abs_pos,
            inherited_floats, containing.height,
        );
        content_height = ch;
        height = clamp_height(
            b, content_height + extras_h(b), containing, ctx,
        );
    }
    b.height = height.max(0.0);
    b.content_height = (b.height - extras_h(b)).max(0.0);

    // Out-of-flow children (need final height for bottom offsets).
    let final_abs_cb = if positioned {
        AbsCb { height: (b.height - b.border.vertical()).max(0.0), ..child_abs_cb }
    } else {
        abs_cb
    };
    if positioned {
        relayout_abspos_descendants(b, ctx, final_abs_cb, abs_pos);
    } else {
        layout_out_of_flow(b, ctx, final_abs_cb, abs_pos);
    }

    // Scrollable overflow extent, from final child positions
    // (abspos included when its containing block is inside).
    update_scroll_extent(b, content_height);

    // Transform translate (visual offset; % of own border box).
    if !b.styles.transform.is_identity() {
        if let Some(tx) = &b.styles.transform.tx {
            b.visual_dx += eval(tx, b.width, b.styles.font_size, ctx).unwrap_or(0.0);
        }
        if let Some(ty) = &b.styles.transform.ty {
            b.visual_dy += eval(ty, b.height, b.styles.font_size, ctx).unwrap_or(0.0);
        }
    }
}

fn control_content_height(b: &LayoutBox, ctx: &Ctx) -> f32 {
    let Some(control) = &b.control else { return 0.0 };
    match control.kind.as_str() {
        "checkbox" | "radio" => 13.0,
        "range" => 21.0,
        "color" => 23.0,
        "textarea" => {
            let rows: f32 = b.attr("rows").and_then(|r| r.parse().ok()).unwrap_or(2.0);
            rows * b.styles.line_height(ctx)
        }
        "select" => {
            let rows: f32 = b.attr("size").and_then(|r| r.parse().ok())
                .filter(|r| *r > 0.0)
                .unwrap_or(if b.attr("multiple").is_some() { 4.0 } else { 1.0 });
            rows * b.styles.line_height(ctx)
        }
        _ => b.styles.line_height(ctx),
    }
}

/// A box was laid out at a provisional position (its abspos
/// descendants were placed against containing-block coordinates
/// derived from that provisional position) and has now moved
/// by (dx, dy) to its final position. Abspos descendants whose
/// containing block is outside this box must shift back by the
/// same amount to stay put; those with auto offsets keep their
/// static position relative to their parent and move with it,
/// per axis. Fixed descendants escape unless a transformed
/// ancestor contains them.
fn shift_escaping_abspos(b: &mut LayoutBox, dx: f32, dy: f32) {
    if dx.abs() < 0.01 && dy.abs() < 0.01 {
        return;
    }
    let cb_inside =
        b.styles.position != Position::Static || !b.styles.transform.is_identity();
    let transformed_inside = !b.styles.transform.is_identity();
    for child in &mut b.children {
        shift_escaping_in(child, dx, dy, cb_inside, transformed_inside);
    }
}

fn shift_escaping_in(
    b: &mut LayoutBox,
    dx: f32,
    dy: f32,
    cb_inside: bool,
    transformed_inside: bool,
) {
    match b.styles.position {
        Position::Absolute => {
            if !cb_inside {
                if b.styles.left.is_some() || b.styles.right.is_some() {
                    b.x -= dx;
                }
                if b.styles.top.is_some() || b.styles.bottom.is_some() {
                    b.y -= dy;
                }
            }
        }
        Position::Fixed => {
            if !transformed_inside {
                if b.styles.left.is_some() || b.styles.right.is_some() {
                    b.x -= dx;
                }
                if b.styles.top.is_some() || b.styles.bottom.is_some() {
                    b.y -= dy;
                }
            }
        }
        _ => {
            let cb_inside = cb_inside
                || b.styles.position != Position::Static
                || !b.styles.transform.is_identity();
            let transformed_inside =
                transformed_inside || !b.styles.transform.is_identity();
            for child in &mut b.children {
                shift_escaping_in(child, dx, dy, cb_inside, transformed_inside);
            }
        }
    }
}

/// Safe alignment for abspos children of a flex container
/// whose containing block is an outer box: the fallback to
/// logical start applies only if the aligned box would
/// overflow that containing block on the logical start side.
/// Layout-time coordinates are provisional (ancestor margins
/// are placed afterwards), so this runs after layout with
/// final absolute coordinates. `cb`/`fixed_cb` are the
/// containing-block padding boxes for abspos/fixed descendants.
fn fix_safe_static_positions(
    b: &mut LayoutBox,
    abs_x: f32,
    abs_y: f32,
    cb: (f32, f32, f32, f32),
    fixed_cb: (f32, f32, f32, f32),
) {
    let is_flex = matches!(b.box_type, BoxType::Flex | BoxType::InlineFlex);
    let (row, reverse, cross_start_is_end) = if is_flex {
        flex_axes(b)
    } else {
        (true, false, false)
    };
    let content_x = abs_x + b.border.left + b.padding.left;
    let content_y = abs_y + b.border.top + b.padding.top;
    for child in &mut b.children {
        if child.box_type == BoxType::None {
            continue;
        }
        let mut child_abs_x = abs_x + child.x + child.visual_dx;
        let mut child_abs_y = abs_y + child.y + child.visual_dy;
        if is_flex && child.is_out_of_flow() {
            let child_cb = if child.styles.position == Position::Fixed {
                fixed_cb
            } else {
                cb
            };
            let (container_main, container_cross) = if row {
                (b.content_width, b.content_height)
            } else {
                (b.content_height, b.content_width)
            };
            let (main_size, cross_size) = if row {
                (
                    child.width + child.margin.horizontal(),
                    child.height + child.margin.vertical(),
                )
            } else {
                (
                    child.height + child.margin.vertical(),
                    child.width + child.margin.horizontal(),
                )
            };
            let direction_reverse = matches!(
                b.styles.flex_direction,
                FlexDirection::RowReverse | FlexDirection::ColumnReverse
            );
            // Main axis (justify-content: safe ...).
            let main_auto = if row {
                child.styles.left.is_none() && child.styles.right.is_none()
            } else {
                child.styles.top.is_none() && child.styles.bottom.is_none()
            };
            if b.styles.justify_content_safe && main_auto && main_size > container_main {
                let margin_start = if row {
                    child_abs_x - child.margin.left
                } else {
                    child_abs_y - child.margin.top
                };
                let overflows_cb = if reverse {
                    let cb_end = if row { child_cb.0 + child_cb.2 } else { child_cb.1 + child_cb.3 };
                    margin_start + main_size > cb_end + 0.5
                } else {
                    let cb_start = if row { child_cb.0 } else { child_cb.1 };
                    margin_start < cb_start - 0.5
                };
                if overflows_cb {
                    // Flush with the logical main-start side of
                    // the flex content box.
                    let content_start = if row { content_x } else { content_y };
                    let target = if direction_reverse {
                        content_start + container_main - main_size
                    } else {
                        content_start
                    };
                    let delta = target - margin_start;
                    if row {
                        child.x += delta;
                        child_abs_x += delta;
                    } else {
                        child.y += delta;
                        child_abs_y += delta;
                    }
                }
            }
            // Cross axis (align-self/align-items: safe ...).
            let align_safe = if child.styles.align_self.is_some() {
                child.styles.align_self_safe
            } else {
                b.styles.align_items_safe
            };
            let cross_auto = if row {
                child.styles.top.is_none() && child.styles.bottom.is_none()
            } else {
                child.styles.left.is_none() && child.styles.right.is_none()
            };
            if align_safe && cross_auto && cross_size > container_cross {
                let margin_start = if row {
                    child_abs_y - child.margin.top
                } else {
                    child_abs_x - child.margin.left
                };
                let overflows_cb = if cross_start_is_end {
                    let cb_end = if row { child_cb.1 + child_cb.3 } else { child_cb.0 + child_cb.2 };
                    margin_start + cross_size > cb_end + 0.5
                } else {
                    let cb_start = if row { child_cb.1 } else { child_cb.0 };
                    margin_start < cb_start - 0.5
                };
                if overflows_cb {
                    let content_start = if row { content_y } else { content_x };
                    let target = if cross_start_is_end {
                        content_start + container_cross - cross_size
                    } else {
                        content_start
                    };
                    let delta = target - margin_start;
                    if row {
                        child.y += delta;
                        child_abs_y += delta;
                    } else {
                        child.x += delta;
                        child_abs_x += delta;
                    }
                }
            }
        }
        let child_cb = if child.styles.position != Position::Static
            || !child.styles.transform.is_identity()
        {
            (
                child_abs_x + child.border.left,
                child_abs_y + child.border.top,
                (child.width - child.border.horizontal()).max(0.0),
                (child.height - child.border.vertical()).max(0.0),
            )
        } else {
            cb
        };
        let child_fixed_cb = if !child.styles.transform.is_identity() {
            (
                child_abs_x + child.border.left,
                child_abs_y + child.border.top,
                (child.width - child.border.horizontal()).max(0.0),
                (child.height - child.border.vertical()).max(0.0),
            )
        } else {
            fixed_cb
        };
        fix_safe_static_positions(child, child_abs_x, child_abs_y, child_cb, child_fixed_cb);
    }
}

fn layout_out_of_flow(b: &mut LayoutBox, ctx: &Ctx, abs_cb: AbsCb, abs_pos: (f32, f32)) {
    for i in 0..b.children.len() {
        if !b.children[i].is_out_of_flow() || b.children[i].box_type == BoxType::None {
            continue;
        }
        let fixed = b.children[i].styles.position == Position::Fixed;
        let cb = if fixed {
            AbsCb { x: 0.0, y: 0.0, width: ctx.vw, height: ctx.vh, rtl: abs_cb.rtl }
        } else {
            abs_cb
        };
        place_abspos_child(b, i, ctx, cb, abs_pos);
    }
}

/// Re-place abspos descendants whose containing block is
/// this (positioned) box, now that its height is final:
/// they were first placed during descendant layout with a
/// provisional containing-block height (0 for an auto-height
/// ancestor), which misplaces bottom/% offsets.
fn relayout_abspos_descendants(
    b: &mut LayoutBox,
    ctx: &Ctx,
    cb: AbsCb,
    abs_pos: (f32, f32),
) {
    for i in 0..b.children.len() {
        if b.children[i].box_type == BoxType::None {
            continue;
        }
        if b.children[i].is_out_of_flow() {
            let fixed = b.children[i].styles.position == Position::Fixed;
            let child_cb = if fixed {
                AbsCb { x: 0.0, y: 0.0, width: ctx.vw, height: ctx.vh, rtl: cb.rtl }
            } else {
                cb
            };
            place_abspos_child(b, i, ctx, child_cb, abs_pos);
        } else if b.children[i].styles.position == Position::Static
            && b.children[i].styles.transform.is_identity()
        {
            let child_abs = (
                abs_pos.0 + b.children[i].x + b.children[i].visual_dx,
                abs_pos.1 + b.children[i].y + b.children[i].visual_dy,
            );
            relayout_abspos_descendants(&mut b.children[i], ctx, cb, child_abs);
        }
    }
}

fn place_abspos_child(
    b: &mut LayoutBox,
    i: usize,
    ctx: &Ctx,
    cb: AbsCb,
    parent_abs: (f32, f32),
) {
    // Provisional layout to learn size (shrink-to-fit).
    let dims = Dimensions::shrink(cb.width, Some(cb.height));
    // Parent flex-container facts for the abspos static
    // position, captured before borrowing the child.
    let parent_flex = if matches!(b.box_type, BoxType::Flex | BoxType::InlineFlex) {
        Some((
            flex_axes(b),
            b.styles.flex_wrap_reverse,
            b.border.left + b.padding.left,
            b.border.top + b.padding.top,
            b.content_width,
            b.content_height,
            b.styles.justify_content,
            b.styles.justify_content_safe,
            b.styles.align_items,
            b.styles.align_items_safe,
            b.styles.flex_direction,
            b.styles.is_vertical(),
            (
                b.border.left,
                b.border.top,
                (b.width - b.border.horizontal()).max(0.0),
                (b.height - b.border.vertical()).max(0.0),
            ),
        ))
    } else {
        None
    };
    let child = &mut b.children[i];
    child.x = cb.x - parent_abs.0;
    child.y = cb.y - parent_abs.1;
    calculate_layout(child, &dims, ctx, cb, (cb.x, cb.y), &[]);
    // Now place by offsets. Both left+right with auto width
    // stretches (re-layout forced).
    let fs = child.styles.font_size;
    let left = child.styles.left.as_ref().and_then(|v| eval(v, cb.width, fs, ctx));
    let right = child.styles.right.as_ref().and_then(|v| eval(v, cb.width, fs, ctx));
    let top = child.styles.top.as_ref().and_then(|v| eval(v, cb.height, fs, ctx));
    let bottom = child.styles.bottom.as_ref().and_then(|v| eval(v, cb.height, fs, ctx));
    // Shrink-to-fit width is capped by the space the offsets
    // leave, not the whole containing block: with left (or
    // right) specified the available width shrinks by it.
    // (Both offsets + auto width stretches, handled below.)
    if child.styles.width.is_none() && !(left.is_some() && right.is_some()) {
        let avail = cb.width
            - left.unwrap_or(0.0)
            - right.unwrap_or(0.0)
            - child.margin.horizontal();
        if child.width > avail + 0.5 && avail > 0.0 {
            let target = avail.max(min_content_width(child, ctx)).min(child.width);
            if (target - child.width).abs() > 0.5 {
                let dims2 = Dimensions {
                    width: cb.width,
                    height: Some(cb.height),
                    forced_width: Some(target),
                    forced_height: None,
                    shrink: true,
                    indefinite_height: false,
                    pct_max_only: false,
                };
                calculate_layout(child, &dims2, ctx, cb, (cb.x, cb.y), &[]);
            }
        }
    }
    // Over-constrained (both offsets + definite size, no auto
    // margins to solve): ignore right in LTR, left in RTL.
    let (left, right) = if left.is_some()
        && right.is_some()
        && child.styles.width.is_some()
        && !child.margin_auto_left
        && !child.margin_auto_right
    {
        if cb.rtl { (None, right) } else { (left, None) }
    } else {
        (left, right)
    };
    if let (Some(l), Some(r)) = (left, right) {
        if child.styles.width.is_none() {
            let target = (cb.width - l - r - child.margin.horizontal()).max(0.0);
            if (target - child.width).abs() > 0.5 {
                let dims2 = Dimensions {
                    width: cb.width,
                    height: Some(cb.height),
                    forced_width: Some(target),
                    forced_height: None,
                    shrink: true,
                    indefinite_height: false,
                    pct_max_only: false,
                };
                calculate_layout(child, &dims2, ctx, cb, (cb.x, cb.y), &[]);
            }
        }
    }
    if let (Some(t), Some(bot)) = (top, bottom) {
        if child.styles.height.is_none() {
            let target = (cb.height - t - bot - child.margin.vertical()).max(0.0);
            if (target - child.height).abs() > 0.5 {
                let dims2 = Dimensions {
                    width: cb.width,
                    height: Some(cb.height),
                    forced_width: Some(child.width),
                    forced_height: Some(target),
                    shrink: true,
                    indefinite_height: false,
                    pct_max_only: false,
                };
                calculate_layout(child, &dims2, ctx, cb, (cb.x, cb.y), &[]);
            }
        }
    }
    // Auto margins solve the constraint equation when both
    // offsets and size are specified (can go negative).
    let (margin_left, margin_right) =
        if left.is_some() && right.is_some()
            && child.styles.width.is_some()
        {
            let remaining = cb.width - left.unwrap() - right.unwrap()
                - child.width
                - if child.margin_auto_left { 0.0 } else { child.margin.left }
                - if child.margin_auto_right { 0.0 } else { child.margin.right };
            match (child.margin_auto_left, child.margin_auto_right) {
                (true, true) => (remaining / 2.0, remaining / 2.0),
                (true, false) => (remaining, child.margin.right),
                (false, true) => (child.margin.left, remaining),
                (false, false) => (child.margin.left, child.margin.right),
            }
        } else {
            (child.margin.left, child.margin.right)
        };
    let (margin_top, margin_bottom) =
        if top.is_some() && bottom.is_some()
            && child.styles.height.is_some()
        {
            let remaining = cb.height - top.unwrap() - bottom.unwrap()
                - child.height
                - if child.margin_auto_top { 0.0 } else { child.margin.top }
                - if child.margin_auto_bottom { 0.0 } else { child.margin.bottom };
            match (child.margin_auto_top, child.margin_auto_bottom) {
                (true, true) => (remaining / 2.0, remaining / 2.0),
                (true, false) => (remaining, child.margin.bottom),
                (false, true) => (child.margin.top, remaining),
                (false, false) => (child.margin.top, child.margin.bottom),
            }
        } else {
            (child.margin.top, child.margin.bottom)
        };
    let mut static_x = child.static_pos
        .map(|(x, _)| x)
        .unwrap_or(b.border.left + b.padding.left);
    let mut static_y = child.static_pos
        .map(|(_, y)| y)
        .unwrap_or(b.border.top + b.padding.top);
    // Abspos child of a flex container: its static position
    // is aligned within the container's content box as if it
    // were the sole flex item — justify-content on the main
    // axis, align-self/align-items on the cross axis, margins
    // included in the aligned margin box (auto margins are
    // already resolved to 0). This holds whether or not the
    // flex container is the containing block.
    if let Some((
        (row, reverse, cross_start_is_end),
        wrap_reverse,
        content_x,
        content_y,
        content_w,
        content_h,
        justify_content,
        justify_content_safe,
        align_items,
        align_items_safe,
        flex_direction,
        _container_vertical,
        parent_pad_box,
    )) = parent_flex
    {
        let cross_reverse = cross_start_is_end ^ wrap_reverse;
        let (container_main, container_cross) = if row {
            (content_w, content_h)
        } else {
            (content_h, content_w)
        };
        let (main_size, cross_size) = if row {
            (
                child.width + child.margin.horizontal(),
                child.height + child.margin.vertical(),
            )
        } else {
            (
                child.height + child.margin.vertical(),
                child.width + child.margin.horizontal(),
            )
        };
        let direction_reverse = matches!(
            flex_direction,
            FlexDirection::RowReverse | FlexDirection::ColumnReverse
        );
        let justify = match justify_content {
            Justify::FlexStart => Justify::Start,
            Justify::FlexEnd => Justify::End,
            Justify::Start if direction_reverse => Justify::End,
            Justify::End if direction_reverse => Justify::Start,
            Justify::Left if row => {
                if reverse { Justify::End } else { Justify::Start }
            }
            Justify::Right if row => {
                if reverse { Justify::Start } else { Justify::End }
            }
            Justify::Left => {
                if direction_reverse { Justify::End } else { Justify::Start }
            }
            Justify::Right
                if matches!(
                    flex_direction,
                    FlexDirection::Row | FlexDirection::RowReverse
                ) =>
            {
                if direction_reverse { Justify::Start } else { Justify::End }
            }
            Justify::Right => {
                if direction_reverse { Justify::End } else { Justify::Start }
            }
            other => other,
        };
        // Offset of the margin box from main-start. Space
        // distribution fallback for the static position is
        // center for space-around/evenly and start for
        // space-between (CSS Align fallback alignment),
        // unlike flex items, which fall back to start.
        let mut main_off = if main_size > container_main
            && matches!(justify, Justify::SpaceAround | Justify::SpaceEvenly)
        {
            (container_main - main_size) / 2.0
        } else {
            distribute(justify, container_main - main_size, 1).0
        };
        let align = resolve_flex_align(
            child,
            child.styles.align_self.unwrap_or(align_items),
            row,
            cross_reverse,
            cross_start_is_end,
            matches!(flex_direction, FlexDirection::Row | FlexDirection::RowReverse),
        );
        let align_safe = if child.styles.align_self.is_some() {
            child.styles.align_self_safe
        } else {
            align_items_safe
        };
        // Offset of the margin box from the physical
        // cross-start edge. Stretch/normal/baseline align as
        // start for an abspos box (its size is already fixed
        // by the abspos sizing rules); last baseline as end.
        let mut cross_off = match align {
            Align::Center => (container_cross - cross_size) / 2.0,
            Align::End | Align::LastBaseline => container_cross - cross_size,
            _ => 0.0,
        };
        let place = |main_off: f32, cross_off: f32| -> (f32, f32) {
            if row {
                (
                    content_x
                        + if reverse {
                            container_main - main_off - main_size
                        } else {
                            main_off
                        },
                    content_y + cross_off,
                )
            } else {
                (
                    content_x + cross_off,
                    content_y
                        + if reverse {
                            container_main - main_off - main_size
                        } else {
                            main_off
                        },
                )
            }
        };
        // Safe alignment: fall back to logical start when
        // the box overflows the flex container — unless the
        // containing block is some outer box and the aligned
        // box does not overflow that containing block on the
        // logical start side, in which case there is nothing
        // to protect against (csswg-drafts#11934).
        let parent_is_cb = (cb.x - (parent_abs.0 + parent_pad_box.0)).abs() < 0.5
            && (cb.y - (parent_abs.1 + parent_pad_box.1)).abs() < 0.5
            && (cb.width - parent_pad_box.2).abs() < 0.5
            && (cb.height - parent_pad_box.3).abs() < 0.5;
        if justify_content_safe && main_size > container_main {
            // Outer containing block: provisional coordinates
            // cannot tell whether the aligned box overflows
            // it (ancestor margins are not in abs_pos), so
            // that case is corrected after layout with final
            // coordinates (fix_safe_static_positions).
            if parent_is_cb {
                main_off = if direction_reverse {
                    container_main - main_size
                } else {
                    0.0
                };
            }
        }
        if align_safe && cross_size > container_cross {
            if parent_is_cb {
                cross_off = if cross_start_is_end {
                    container_cross - cross_size
                } else {
                    0.0
                };
            }
        }
        let (sx, sy) = place(main_off, cross_off);
        static_x = sx;
        static_y = sy;
    }
    child.x = match (left, right) {
        (Some(l), _) => cb.x - parent_abs.0 + l + margin_left,
        (None, Some(r)) => {
            cb.x - parent_abs.0 + cb.width - r - margin_right - child.width
        }
        (None, None) => static_x + margin_left,
    };
    child.y = match (top, bottom) {
        (Some(t), _) => cb.y - parent_abs.1 + t + margin_top,
        (None, Some(bot)) => {
            cb.y - parent_abs.1 + cb.height - bot - margin_bottom - child.height
        }
        (None, None) => static_y + margin_top,
    };
}

// ---------------------------------------------------------------------
// Block + inline layout
// ---------------------------------------------------------------------

/// Floats visible inside a block child at (child_x, child_y)
/// (relative to the parent's border box), translated into the
/// child's border-box coordinates. Empty for a BFC child: its
/// interior is a fresh float context (avoidance is handled by
/// the parent narrowing/pushing the child itself).
fn floats_for_child(
    floats: &[FloatBox],
    content_x: f32,
    child_x: f32,
    child_y: f32,
    child: &LayoutBox,
) -> Vec<FloatBox> {
    if establishes_bfc(child) {
        return Vec::new();
    }
    floats
        .iter()
        .map(|f| FloatBox {
            x: content_x + f.x - child_x,
            y_start: f.y_start - child_y,
            y_end: f.y_end - child_y,
            ..*f
        })
        .collect()
}

/// Merge a laid-out block child's escaping floats into the
/// parent's list (parent-local coordinates), skipping exact
/// duplicates (inherited floats escape back up unchanged).
fn merge_escaping(floats: &mut Vec<FloatBox>, child: &LayoutBox, content_x: f32) {
    for f in &child.escaping_floats {
        let cand = FloatBox {
            x: child.x + f.x - content_x,
            y_start: child.y + f.y_start,
            y_end: child.y + f.y_end,
            ..*f
        };
        let dup = floats.iter().any(|g| {
            g.side == cand.side
                && (g.x - cand.x).abs() < 0.01
                && (g.width - cand.width).abs() < 0.01
                && (g.y_start - cand.y_start).abs() < 0.01
                && (g.y_end - cand.y_end).abs() < 0.01
        });
        if !dup {
            floats.push(cand);
        }
    }
}

/// Extra x offset from auto horizontal margins, relative to
/// the specified margin-left: both auto centres the box in
/// the containing width, left-only pushes it to the right
/// edge. (Self-collapsing boxes take this path too: a
/// float-only block with margin:0 auto centres.)
///
/// The auto margin on the inline-start side never resolves
/// negative (CSS2.1 10.3.3 as amended; margin-auto-on-block-
/// box): when the box is wider than its containing block,
/// margin-left:auto in LTR (margin-right:auto in RTL) is 0
/// and the inline-end margin absorbs the over-constraint,
/// going negative if it must. The inline-end auto margin
/// may resolve negative.
fn auto_margin_offset(child: &LayoutBox, content_w: f32, rtl: bool) -> f32 {
    let leftover = content_w - child.width - child.margin.horizontal();
    match (child.margin_auto_left, child.margin_auto_right) {
        (true, true) => {
            if leftover >= 0.0 {
                leftover / 2.0
            } else if rtl {
                // margin-right:auto clamps to 0; margin-left
                // takes the whole negative leftover.
                leftover
            } else {
                0.0
            }
        }
        (true, false) => {
            if rtl {
                // Inline-end auto margin: may go negative.
                leftover
            } else {
                leftover.max(0.0)
            }
        }
        (false, true) => {
            if rtl && leftover < 0.0 {
                // Inline-start auto margin clamps to 0, so
                // the box packs against the right edge and
                // the specified margin-left is ignored.
                leftover
            } else {
                0.0
            }
        }
        (false, false) => {
            if rtl
                && child
                    .styles
                    .width
                    .as_ref()
                    .map(|w| sizing_keyword(w).is_none())
                    .unwrap_or(false)
            {
                // Over-constrained in RTL: margin-left is
                // ignored, so a definite-width block packs
                // against the right.
                leftover
            } else {
                0.0
            }
        }
    }
}

/// Record how far an outside list marker must shift right to
/// sit beside a left float overlapping the item's top (the
/// marker aligns with the shortened first line box).
fn set_marker_float_offset(child: &mut LayoutBox, floats: &[FloatBox], content_x: f32) {
    if child.list_marker.is_none() {
        return;
    }
    let mut right = 0.0f32;
    for f in floats {
        if f.side == Float::Left && f.y_start <= child.y + 0.5 && f.y_end > child.y + 0.5 {
            right = right.max(f.x + f.width);
        }
    }
    // Outside marker paints at the border edge, inside marker
    // at the content edge; both align with the shortened
    // first line box beside the float.
    let base = if child.styles.list_style_inside {
        child.x + child.border.left + child.padding.left
    } else {
        child.x
    };
    child.marker_dx = (content_x + right - base).max(0.0);
}

/// Lay out children of a block container; returns content height.
fn layout_block_children(
    b: &mut LayoutBox,
    definite_height: Option<f32>,
    ctx: &Ctx,
    abs_cb: AbsCb,
    abs_pos: (f32, f32),
    inherited_floats: &[FloatBox],
    inherited_height_basis: Option<f32>,
) -> f32 {
    split_text_children(b);
    let content_x = b.border.left + b.padding.left;
    let content_y = b.border.top + b.padding.top;
    let content_w = b.content_width;
    let child_height_basis = definite_height
        .map(|h| (h - extras_h(b)).max(0.0))
        .or_else(|| {
            if ctx.quirks {
                inherited_height_basis
            } else {
                None
            }
        });
    let mut cursor = content_y;
    let mut prev_bottom_margin: Option<f32> = None;
    // Floats from ancestors in the same BFC (uncle floats):
    // line boxes wrap around them, clearance and BFC avoidance
    // see them, and new floats must not overlap them. A BFC
    // root starts a fresh float context.
    let own_bfc = establishes_bfc(b);
    let mut floats: Vec<FloatBox> = if own_bfc {
        Vec::new()
    } else {
        inherited_floats
            .iter()
            .map(|f| FloatBox { x: f.x - content_x, ..*f })
            .collect()
    };
    let inherited_len = floats.len();
    // (start, end, top, last line top, height) of the inline run
    // immediately before the current position, for float anchoring.
    // (start, end, top, last line top, height, last line w/h, indent)
    let mut prev_inline: Option<(usize, usize, f32, f32, f32, f32, f32, f32)> = None;
    // text-indent applies to the first formatted line of the
    // block container: the first inline run before any block
    // or non-empty inline content.
    let mut seen_content = false;
    // Bottoms of floats nested in previous non-BFC descendants.
    let mut nested_float_left = b.float_clear_left;
    let mut nested_float_right = b.float_clear_right;
    let mut i = 0usize;
    while i < b.children.len() {
        if b.children[i].box_type == BoxType::None {
            i += 1;
            continue;
        }
        if b.children[i].is_out_of_flow() {
            // Record static position at the current flow point:
            // an inline-level abspos box sits in the current
            // line box after the preceding inline content; a
            // block-level one at the block flow point, aligned
            // to the inline-start side (right in RTL).
            let gap = prev_bottom_margin.unwrap_or(0.0);
            let child = &b.children[i];
            let static_pos = if child.styles.was_inline {
                match prev_inline {
                    // Intervening display:none / out-of-flow /
                    // float boxes do not break the line: the
                    // abspos box still sits after the preceding
                    // inline content on its line.
                    Some((start, end, top, last_top, h, _, _, _))
                        if end <= i
                            && b.children[end..i]
                                .iter()
                                .all(|c| line_transparent(c)) =>
                    {
                        // A forced break ends the line: the
                        // hypothetical box is alone at the
                        // start of the next line, not after
                        // the content before the break
                        // (hypothetical-inline-alone-on-
                        // second-line).
                        let ends_br = b.children[start..end]
                            .iter()
                            .rev()
                            .find(|c| !is_whitespace_text(c))
                            .map(|c| c.tag == "br")
                            .unwrap_or(false);
                        if ends_br {
                            if b.styles.direction_rtl {
                                let est_w = definite_width_value(
                                    child,
                                    Some(content_w),
                                    ctx,
                                )
                                .unwrap_or_else(|| {
                                    natural_width(child, ctx)
                                });
                                (
                                    content_x + content_w - est_w
                                        - margin_estimate(child, ctx),
                                    top + h,
                                )
                            } else if b.box_type == BoxType::Inline
                                || b.inline_decorated
                            {
                                // Inside an inline box, the
                                // continuation fragment has no
                                // start padding/border: the
                                // hypothetical box sits at the
                                // containing block's inline
                                // start, not inside the inline's
                                // padding (which applied only to
                                // the first fragment).
                                (-b.margin.left, top + h)
                            } else {
                                (content_x, top + h)
                            }
                        } else if b.styles.direction_rtl {
                            // After preceding content in RTL,
                            // the hypothetical box sits to its
                            // left: margin-box right edge at
                            // the preceding content's left edge.
                            let mut line_start =
                                content_x + content_w;
                            for j in start..end {
                                let atom = &b.children[j];
                                if atom.y >= last_top - 1.0
                                    && !is_whitespace_text(atom)
                                {
                                    line_start = line_start.min(
                                        atom.x - atom.margin.left,
                                    );
                                }
                            }
                            let est_w = definite_width_value(
                                child,
                                Some(content_w),
                                ctx,
                            )
                            .unwrap_or_else(|| {
                                natural_width(child, ctx)
                            });
                            (
                                line_start - est_w
                                    - margin_estimate(child, ctx),
                                last_top,
                            )
                        } else {
                            let mut line_end = content_x;
                            for j in start..end {
                                let atom = &b.children[j];
                                if atom.y >= last_top - 1.0 {
                                    line_end = line_end.max(
                                        atom.x + atom.width
                                            + atom.margin.right,
                                    );
                                }
                            }
                            (line_end, last_top)
                        }
                    }
                    _ if b.styles.direction_rtl => {
                        // First on its line in RTL: the
                        // hypothetical box's margin-box right
                        // edge is at the containing block's
                        // right edge (abspos-block-level-001).
                        let est_w = definite_width_value(
                            child,
                            Some(content_w),
                            ctx,
                        )
                        .unwrap_or_else(|| natural_width(child, ctx));
                        (
                            content_x + content_w - est_w
                                - margin_estimate(child, ctx),
                            cursor + gap,
                        )
                    }
                    _ => (content_x, cursor + gap),
                }
            } else if b.styles.direction_rtl {
                let est_w = definite_width_value(child, Some(content_w), ctx)
                    .unwrap_or_else(|| natural_width(child, ctx));
                let margins = margin_estimate(child, ctx);
                (
                    content_x + content_w - est_w - margins,
                    cursor + gap,
                )
            } else {
                (content_x, cursor + gap)
            };
            // A block-level abspos box inside an inline box
            // hypothetically splits it: the block's static
            // position is at the containing block's inline
            // start (not inside the inline's padding/border),
            // below the preceding fragment's line box. That
            // line box is zero-height when the fragment has
            // no content and no start margin/padding/border,
            // and one line-height tall when it has start
            // extras (static-inside-inline-002 vs -003).
            let static_pos = if !child.styles.was_inline
                && (b.box_type == BoxType::Inline || b.inline_decorated)
                && !b.styles.direction_rtl
            {
                // A preceding whitespace-only run (height 0)
                // is not preceding content.
                let no_preceding = prev_inline
                    .map(|(_, _, _, _, h, _, _, _)| h < 0.5)
                    .unwrap_or(true)
                    && prev_bottom_margin.is_none()
                    && (cursor - content_y).abs() < 0.5;
                // Any one non-zero start extra counts, even
                // when they cancel (margin -100 + border 100).
                let has_start_extras = b.margin.left.abs() > 0.01
                    || b.border.left.abs() > 0.01
                    || b.padding.left.abs() > 0.01;
                let y = if no_preceding && has_start_extras {
                    content_y + b.styles.line_height(ctx)
                } else {
                    static_pos.1
                };
                (-b.margin.left, y)
            } else {
                static_pos
            };
            b.children[i].static_pos = Some(static_pos);
            i += 1;
            continue;
        }
        // Floats: out of flow, anchored at the current cursor.
        if b.children[i].styles.float != Float::None {
            let side = b.children[i].styles.float;
            // A float after inline content anchors at the top of
            // the line box it occurs in, not below the whole run.
            // Bottom of the line the float occurs in, when
            // that line has content: a float as wide as the
            // containing block cannot fit beside any line
            // content, so it is shifted below that line box
            // (CSS2 float placement rules 5/6) instead of
            // overlapping it and pushing the text down.
            let mut line_bottom: Option<f32> = None;
            let anchor_y = match prev_inline {
                Some((start, end, top, last_top, h, last_w, last_h, _))
                    if end <= i && h > 0.0
                        && b.children[end..i]
                            .iter()
                            .all(|c| line_transparent(c)) =>
                {
                    let ends_br = b.children[start..end].iter().rev()
                        .find(|c| !is_whitespace_text(c))
                        .map(|c| c.tag == "br")
                        .unwrap_or(false);
                    // If the preceding line overflows the
                    // container and an out-of-flow box after
                    // it wraps to the next line, the float
                    // goes there too
                    // (float-after-wrapped-out-of-flow-box).
                    // A float directly after overflowing
                    // nowrap text stays at the line top
                    // (float-nowrap-3 reference).
                    let wrapped_oof = last_w > content_w + 0.5
                        && b.children[end..i]
                            .iter()
                            .any(|c| c.is_out_of_flow());
                    if ends_br || wrapped_oof {
                        top + h
                    } else {
                        if last_w > 0.5 {
                            line_bottom = Some(last_top + last_h);
                        }
                        last_top
                    }
                }
                // After a block, the float's top margin edge
                // sits below the block's bottom margin.
                _ => cursor + prev_bottom_margin.unwrap_or(0.0),
            };
            let dims = Dimensions::shrink(content_w, child_height_basis);
            let child_abs = (abs_pos.0 + content_x, abs_pos.1 + anchor_y);
            let child = &mut b.children[i];
            child.x = content_x;
            child.y = anchor_y;
            calculate_layout(child, &dims, ctx, abs_cb, child_abs, &[]);
            let fw = child.width + child.margin.horizontal();
            let fh = child.height + child.margin.vertical();
            // Placement: as high as possible, then as far to
            // its side as possible, without overlapping earlier
            // floats. Top may not be above an earlier float's
            // top, the current cursor, or cleared floats' bottoms.
            let mut y0 = anchor_y;
            if fw >= content_w - 0.5 {
                if let Some(bottom) = line_bottom {
                    y0 = y0.max(bottom);
                }
            }
            for f in &floats {
                y0 = y0.max(f.y_start);
            }
            let clear = child.styles.clear.clone();
            if !clear.is_empty() && clear != "none" {
                for f in &floats {
                    if clear == "both"
                        || (clear == "left" && f.side == Float::Left)
                        || (clear == "right" && f.side == Float::Right)
                    {
                        y0 = y0.max(f.y_end);
                    }
                }
            }
            let mut candidates: Vec<f32> = vec![y0];
            for f in &floats {
                if f.y_end > y0 {
                    candidates.push(f.y_end);
                }
            }
            candidates.sort_by(|a, b| a.partial_cmp(b).unwrap());
            candidates.dedup();
            let mut placed: Option<(f32, f32)> = None;
            for &fy in &candidates {
                let mut left_bound = 0.0f32;
                let mut right_bound = content_w;
                for f in &floats {
                    if fy < f.y_end && (fy + fh > f.y_start || fy >= f.y_start) {
                        match f.side {
                            Float::Left => {
                                left_bound = left_bound.max(f.x + f.width);
                            }
                            Float::Right => {
                                right_bound = right_bound.min(f.x);
                            }
                            Float::None => {}
                        }
                    }
                }
                let edge_fx = if side == Float::Left {
                    0.0
                } else {
                    content_w - fw
                };
                let edge_overlaps = floats.iter().any(|f| {
                    f.width > 0.5
                        && edge_fx < f.x + f.width - 0.5
                        && edge_fx + fw > f.x + 0.5
                        && fy < f.y_end - 0.5
                        && (fy + fh > f.y_start + 0.5 || fy >= f.y_start)
                });
                if fw <= right_bound - left_bound + 0.5
                    || (fw > content_w + 0.5 && !edge_overlaps)
                    || fy == *candidates.last().unwrap()
                {
                    if fw > right_bound - left_bound + 0.5
                        && fw > content_w + 0.5 && !edge_overlaps
                    {
                        placed = Some((edge_fx, fy));
                        break;
                    }
                    let fx = if side == Float::Left {
                        left_bound
                    } else {
                        right_bound - fw
                    };
                    placed = Some((fx, fy));
                    break;
                }
            }
            let (fx, fy) = placed.unwrap_or((0.0, y0));
            child.y = fy + child.margin.top;
            child.x = content_x + fx + child.margin.left;
            shift_escaping_abspos(child, child.x - content_x, child.y - anchor_y);
            floats.push(FloatBox {
                side,
                width: fw,
                x: fx,
                y_start: fy,
                y_end: fy + fh,
            });
            i += 1;
            if let Some(prev) = prev_inline.take() {
                let (start, end, top, _, old_h, last_w, _, indent) = prev;
                let only_floats_between = b.children[end..i - 1]
                    .iter()
                    .all(|c| line_transparent(c));
                // A nowrap/pre run that cannot fit in the
                // line shortened by a float occurring after
                // it stays on its line and the float overlaps
                // the overflow (float-nowrap-1). Re-laying it
                // out would shift it below the float, as if
                // the float had preceded it. A run that does
                // fit beside the float is re-laid out normally
                // (float-nowrap-5: the text moves right of
                // the left float).
                let nowrap_overflow = matches!(
                    b.styles.white_space,
                    WhiteSpace::Nowrap | WhiteSpace::Pre
                ) && last_w > (content_w - fw).max(0.0) + 0.5;
                if end < i && only_floats_between && old_h > 0.0
                    && !nowrap_overflow
                {
                    let (new_h, last_top, last_w, last_h) = layout_inline_run(
                        b,
                        start,
                        end,
                        content_x,
                        top,
                        content_w,
                        child_height_basis,
                        ctx,
                        abs_cb,
                        abs_pos,
                        &floats,
                        0.0,
                        0.0,
                        indent,
                    );
                    cursor += new_h - old_h;
                    prev_inline = Some((start, end, top, last_top, new_h, last_w, last_h, indent));
                } else {
                    prev_inline = Some(prev);
                }
            }
            continue;
        }
        if b.children[i].tag == "br"
            && !b.children[i].styles.clear.is_empty()
            && b.children[i].styles.clear != "none"
        {
            // <br clear=...> introduces clearance, no line box.
            let clear = b.children[i].styles.clear.clone();
            for f in &floats {
                if clear == "both"
                    || (clear == "left" && f.side == Float::Left)
                    || (clear == "right" && f.side == Float::Right)
                {
                    cursor = cursor.max(f.y_end);
                }
            }
            prev_bottom_margin = Some(0.0);
            prev_inline = None;
            seen_content = true;
            i += 1;
            continue;
        }
        if b.children[i].is_inline_level() {
            // Inline run: consecutive inline-level children.
            let start = i;
            while i < b.children.len()
                && b.children[i].box_type != BoxType::None
                && !b.children[i].is_out_of_flow()
                && b.children[i].styles.float == Float::None
                && b.children[i].is_inline_level()
            {
                i += 1;
            }
            // A run of only whitespace and <br clear=...> is
            // pure clearance: it pushes the cursor below the
            // cleared floats and generates no line box of its
            // own (the whitespace collapses away).
            if b.children[start..i].iter().all(|c| {
                is_whitespace_text(c)
                    || (c.tag == "br"
                        && !c.styles.clear.is_empty()
                        && c.styles.clear != "none")
            }) && b.children[start..i].iter().any(|c| c.tag == "br") {
                for k in start..i {
                    let clear = b.children[k].styles.clear.clone();
                    if b.children[k].tag == "br" {
                        for f in &floats {
                            if clear == "both"
                                || (clear == "left" && f.side == Float::Left)
                                || (clear == "right" && f.side == Float::Right)
                            {
                                cursor = cursor.max(f.y_end);
                            }
                        }
                        if clear == "both" || clear == "left" {
                            cursor = cursor.max(nested_float_left);
                        }
                        if clear == "both" || clear == "right" {
                            cursor = cursor.max(nested_float_right);
                        }
                    }
                }
                prev_bottom_margin = Some(0.0);
                prev_inline = None;
                seen_content = true;
                continue;
            }
            // A preceding block's bottom margin applies before
            // the line box (it does not collapse with inline
            // content). Inline content separated from the
            // previous run only by floats continues on the same
            // line, beside the float.
            let continuation = match prev_inline {
                Some((pstart, pend, ptop, plast_top, ph, plast_w, plast_h, _))
                    if pend < start && ph > 0.0
                        && b.children[pend..start]
                            .iter()
                            .all(|c| line_transparent(c))
                        && !b.children[pstart..pend].iter().rev()
                            .find(|c| !is_whitespace_text(c))
                            .map(|c| c.tag == "br")
                            .unwrap_or(false) =>
                {
                    // A collapsed space adjoining the float
                    // still separates the runs: the previous
                    // line width trims its trailing space and
                    // the continuation trims its leading space,
                    // so add the single space back here.
                    let ends_space = b.children[pstart..pend].iter().rev()
                        .find(|c| c.box_type != BoxType::None)
                        .map(|c| {
                            !matches!(c.styles.white_space,
                                WhiteSpace::Pre | WhiteSpace::PreWrap)
                                && box_text(c).ends_with(is_css_space)
                        })
                        .unwrap_or(false);
                    let starts_space = b.children[start..i].iter()
                        .find(|c| c.box_type != BoxType::None)
                        .map(|c| {
                            !matches!(c.styles.white_space,
                                WhiteSpace::Pre | WhiteSpace::PreWrap)
                                && box_text(c).starts_with(is_css_space)
                        })
                        .unwrap_or(false);
                    let space_w = if (ends_space || starts_space) && plast_w > 0.0 {
                        text_width(&b.children[start], " ")
                    } else {
                        0.0
                    };
                    Some((ptop, plast_top, ph, plast_w + space_w, plast_h))
                }
                _ => None,
            };
            let run_has_content = b.children[start..i].iter().any(|c| {
                !is_whitespace_text(c)
            });
            if continuation.is_some() && !run_has_content {
                continue;
            }
            let (mut run_top, first_offset, first_h) = match continuation {
                Some((_, plast_top, _, plast_w, plast_h)) => {
                    (plast_top, plast_w, plast_h)
                }
                None => (cursor + prev_bottom_margin.unwrap_or(0.0), 0.0, 0.0),
            };
            let indent = if seen_content || continuation.is_some() {
                0.0
            } else {
                b.styles
                    .text_indent
                    .as_ref()
                    .and_then(|raw| eval(raw, content_w, b.styles.font_size, ctx))
                    .unwrap_or(0.0)
            };
            if continuation.is_none() {
                // <br clear>: clearance below the named floats.
                for k in start..i {
                    let clear = b.children[k].styles.clear.clone();
                    if b.children[k].tag == "br"
                        && !clear.is_empty() && clear != "none"
                    {
                        for f in &floats {
                            if clear == "both"
                                || (clear == "left" && f.side == Float::Left)
                                || (clear == "right" && f.side == Float::Right)
                            {
                                run_top = run_top.max(f.y_end);
                            }
                        }
                        if clear == "both" || clear == "left" {
                            run_top = run_top.max(nested_float_left);
                        }
                        if clear == "both" || clear == "right" {
                            run_top = run_top.max(nested_float_right);
                        }
                    }
                }
            }
            let (run_height, last_line_top, last_w, last_h) = layout_inline_run(
                b,
                start,
                i,
                content_x,
                run_top,
                content_w,
                child_height_basis,
                ctx,
                abs_cb,
                abs_pos,
                &floats,
                first_offset,
                first_h,
                indent,
            );
            match continuation {
                Some((ptop, plast_top, ph, _, _)) => {
                    let total_h = ph.max((plast_top - ptop) + run_height);
                    prev_inline = Some((
                        start, i, ptop, last_line_top, total_h, last_w, last_h, indent,
                    ));
                    if total_h > 0.0 {
                        seen_content = true;
                        cursor = ptop + total_h;
                        prev_bottom_margin = Some(0.0);
                    }
                }
                None => {
                    prev_inline = Some((
                        start, i, run_top, last_line_top, run_height,
                        last_w, last_h, indent,
                    ));
                    if run_height > 0.0 {
                        seen_content = true;
                        cursor = run_top + run_height;
                        prev_bottom_margin = Some(0.0);
                    }
                }
            }
            continue;
        }
        // Block-level child. Clearance: if the hypothetical
        // border-top (margins collapsed as if 'clear' were none)
        // is above a cleared float's bottom margin edge, push it
        // to that edge; the top margin is absorbed into the
        // clearance rather than added below the float. Nested
        // floats in non-BFC descendants count too.
        if !b.children[i].styles.clear.is_empty() && b.children[i].styles.clear != "none" {
            let clear = b.children[i].styles.clear.clone();
            let mut float_bottom = 0.0f32;
            for f in &floats {
                if clear == "both"
                    || (clear == "left" && f.side == Float::Left)
                    || (clear == "right" && f.side == Float::Right)
                {
                    float_bottom = float_bottom.max(f.y_end);
                }
            }
            if clear == "both" || clear == "left" {
                float_bottom = float_bottom.max(nested_float_left);
            }
            if clear == "both" || clear == "right" {
                float_bottom = float_bottom.max(nested_float_right);
            }
            // Clearance is only introduced if the hypothetical
            // position (including the top margin) is not
            // already past the float.
            let parent_collapse_top = !own_bfc
                && b.border.top == 0.0 && b.padding.top == 0.0;
            let gap0 = match prev_bottom_margin {
                Some(prev) => collapse_margins(
                    prev,
                    effective_margin_top(&b.children[i], content_w, child_height_basis, ctx),
                ),
                None if parent_collapse_top => 0.0,
                None => effective_margin_top(&b.children[i], content_w, child_height_basis, ctx),
            };
            if cursor + gap0 < float_bottom {
                cursor = float_bottom - gap0;
            }
        }
        // Self-collapsing empty block: its top and bottom
        // margins collapse with each other and with adjoining
        // sibling margins, and it does not advance the cursor.
        {
            let child = &b.children[i];
            let parent_collapses_top = !establishes_bfc(b)
                && b.border.top == 0.0
                && b.padding.top == 0.0;
            let empty = is_self_collapsing(child, content_w, child_height_basis, ctx);
            if empty && prev_bottom_margin.is_none() && parent_collapses_top {
                // Leading self-collapsing box (possibly holding
                // an adjoining float): its margins collapse
                // through the parent's top, so it sits at the
                // content top and the next in-flow box is still
                // adjoining (its margin already accounted in
                // the parent's effective top margin).
                let dims = Dimensions::child(content_w, child_height_basis);
                let inh = floats_for_child(
                    &floats, content_x, content_x, cursor, &b.children[i],
                );
                let child = &mut b.children[i];
                child.x = content_x;
                child.y = cursor;
                let child_abs = (abs_pos.0 + child.x, abs_pos.1 + child.y);
                calculate_layout(child, &dims, ctx, abs_cb, child_abs, &inh);
                child.x = content_x + child.margin.left
                    + auto_margin_offset(child, content_w, b.styles.direction_rtl);
                set_marker_float_offset(child, &floats, content_x);
                let child_ref = &b.children[i];
                merge_escaping(&mut floats, child_ref, content_x);
                prev_inline = None;
                i += 1;
                continue;
            }
            if empty && (prev_bottom_margin.is_some() || !parent_collapses_top) {
                // Margins collapsing through a self-collapsing
                // box include descendant margins that adjoin its
                // top/bottom (e.g. a width:0 container whose
                // children's margins collapse through it, or a
                // block-in-inline as only child).
                let mt = effective_margin_top(child, content_w, child_height_basis, ctx);
                let mb = effective_margin_bottom(child, content_w, child_height_basis, ctx);
                let combined = collapse_margins(
                    collapse_margins(prev_bottom_margin.unwrap_or(0.0), mt),
                    mb,
                );
                // The box's own border-top is positioned as
                // if it had a non-zero bottom border: only
                // its top margin (collapsed with the previous
                // margin) counts, not the combined margin
                // that adjoining following content sees. This
                // matters for float/abspos descendants, whose
                // containing block is this box.
                let top_gap = collapse_margins(prev_bottom_margin.unwrap_or(0.0), mt);
                let dims = Dimensions::child(content_w, child_height_basis);
                let inh = floats_for_child(
                    &floats, content_x, content_x, cursor + top_gap,
                    &b.children[i],
                );
                let child = &mut b.children[i];
                child.x = content_x;
                child.y = cursor + top_gap;
                let child_abs = (abs_pos.0 + child.x, abs_pos.1 + child.y);
                calculate_layout(child, &dims, ctx, abs_cb, child_abs, &inh);
                let auto_off = auto_margin_offset(child, content_w, b.styles.direction_rtl);
                child.x = content_x + child.margin.left + auto_off;
                set_marker_float_offset(child, &floats, content_x);
                shift_escaping_abspos(child, child.margin.left + auto_off, 0.0);
                let child_ref = &b.children[i];
                merge_escaping(&mut floats, child_ref, content_x);
                prev_bottom_margin = Some(combined);
                prev_inline = None;
                i += 1;
                continue;
            }
        }
        // BFC block boxes must not overlap floats: narrow to
        // the space beside them, or push below when the box
        // cannot fit there (specified/min width too large,
        // margins leaving no room, or negative margins inflating
        // the auto width beyond the space beside the float).
        // BFC avoidance may need retries: the box's height is
        // only known after layout, and a taller box may overlap
        // a deeper float than the one beside its top edge. Then
        // narrow an auto-width box to fit beside that float, or
        // push it below.
        let mut bfc_forced_w: Option<f32> = None;
        let mut bfc_forced_x: Option<f32> = None;
        let mut bfc_attempts = 0usize;
        loop {
        bfc_attempts += 1;
        let gap_estimate = {
            let parent_collapse_top = !own_bfc
                && b.border.top == 0.0 && b.padding.top == 0.0;
            let mut gap = match prev_bottom_margin {
                Some(prev) => collapse_margins(
                    prev, effective_margin_top(&b.children[i], content_w, child_height_basis, ctx)),
                None if parent_collapse_top => 0.0,
                None => effective_margin_top(&b.children[i], content_w, child_height_basis, ctx),
            };
            if prev_bottom_margin.map_or(true, |p| p.abs() < 0.01)
                && cursor.abs() < 0.01 && !parent_collapse_top {
                if let Some(side) = leading_clear(&b.children[i]) {
                    let bottom = floats.iter()
                        .filter(|f| side == "both"
                            || (side == "left" && f.side == Float::Left)
                            || (side == "right" && f.side == Float::Right))
                        .map(|f| f.y_end)
                        .fold(0.0f32, f32::max);
                    if bottom > cursor + gap + 0.5 {
                        // Clearance will be introduced inside:
                        // the cleared margin does not collapse
                        // through this box's top.
                        gap = gap.min(child_margin_top_estimate(
                            &b.children[i], content_w, ctx));
                    }
                }
            }
            gap
        };
        let child_is_bfc = establishes_bfc(&b.children[i]);
        let mut bfc_left = 0.0f32;
        let mut bfc_right = 0.0f32;
        // Border-box left offset when narrowed beside a float:
        // the float absorbs part of margin-left, so the box sits
        // at max(float edge, margin-left), not their sum.
        let mut bfc_x_offset: Option<f32> = None;
        let mut bfc_dims_w: Option<f32> = None;
        if child_is_bfc && !floats.is_empty() {
            for _ in 0..=floats.len() {
                let y = cursor + gap_estimate;
                bfc_left = 0.0;
                bfc_right = 0.0;
                let mut overlap_bottom: Option<f32> = None;
                // A zero-width float does not absorb negative
                // margins by itself: the border box may cross
                // its (degenerate) margin box. It still bounds
                // post-layout narrowing when a nonzero float
                // deeper down forces the box narrower.
                let mut left_float = false;
                let mut right_float = false;
                for f in &floats {
                    if y >= f.y_start && y < f.y_end {
                        if f.width > 0.5 {
                            match f.side {
                                Float::Left => left_float = true,
                                Float::Right => right_float = true,
                                Float::None => {}
                            }
                            overlap_bottom = Some(
                                overlap_bottom.map(|b: f32| b.min(f.y_end)).unwrap_or(f.y_end),
                            );
                            match f.side {
                                Float::Left => bfc_left = bfc_left.max(f.x + f.width),
                                Float::Right => {
                                    bfc_right = bfc_right.max(content_w - f.x)
                                }
                                Float::None => {}
                            }
                        }
                    }
                }
                if !left_float && !right_float {
                    break;
                }
                let avail = (content_w - bfc_left - bfc_right).max(0.0);
                let child = &b.children[i];
                let margin_of = |raw: &str| {
                    if raw.trim().eq_ignore_ascii_case("auto") {
                        0.0
                    } else {
                        eval(raw, content_w, child.styles.font_size, ctx).unwrap_or(0.0)
                    }
                };
                let margin_l = margin_of(&child.styles.margin[3]);
                let margin_r = margin_of(&child.styles.margin[1]);
                let extras = extras_estimate_w(child, ctx);
                let min_w = child.styles.min_width.as_ref().and_then(|raw| {
                    if let Some(kw) = sizing_keyword(raw) {
                        Some(match kw {
                            SizingKw::MinContent => min_content_width(child, ctx),
                            _ => natural_width(child, ctx),
                        })
                    } else {
                        eval(raw, content_w, child.styles.font_size, ctx).map(|v| {
                            if child.styles.box_sizing_border { v } else { v + extras }
                        })
                    }
                });
                // width:stretch is auto-like for BFC avoidance:
                // it fills the available space (and negative
                // margins inflate it past the float exactly as
                // with width:auto), it is not a specified
                // max-content width.
                let specified_w = definite_width_value(child, Some(content_w), ctx)
                    .or_else(|| {
                        child.styles.width.as_ref().and_then(|raw| {
                            sizing_keyword(raw).and_then(|kw| match kw {
                                SizingKw::MinContent => {
                                    Some(min_content_width(child, ctx))
                                }
                                SizingKw::Stretch(_) => None,
                                _ => Some(natural_width(child, ctx)),
                            })
                        })
                    });
                // Work in logical (line-start) coordinates:
                // the large-margin asymmetry is between the
                // line-start and line-end sides, so RTL
                // mirrors the physical sides.
                let rtl = b.styles.direction_rtl;
                let (start_float, end_float) = if rtl {
                    (right_float, left_float)
                } else {
                    (left_float, right_float)
                };
                let (gap_start, gap_end) = if rtl {
                    (bfc_right, bfc_left)
                } else {
                    (bfc_left, bfc_right)
                };
                let (margin_start, margin_end) = if rtl {
                    (margin_r, margin_l)
                } else {
                    (margin_l, margin_r)
                };
                let gap_end_edge = content_w - gap_end;
                // Auto width: a negative margin is absorbed at
                // the gap edge and the box fills the space
                // beside the float. Specified width: the margin
                // is honoured unless a float on that side bars
                // the border box from crossing it, so a box
                // pulled towards line-start by a negative
                // margin can sit beside a line-end float (and
                // overflow the containing block on the side
                // with no float).
                let x_start_cand = match specified_w {
                    Some(_) if !start_float => margin_start,
                    _ => gap_start.max(margin_start),
                };
                let min_c = if specified_w.is_none() {
                    min_content_width_raw(child, None, None, ctx)
                } else {
                    0.0
                };
                let w_auto = (content_w - margin_end.max(gap_end)) - x_start_cand;
                // The used auto width is floored by the border/
                // padding extras, min-width and min-content; a
                // large line-end margin is clamped to make room
                // for that floor instead of pushing the box
                // below the float, as long as the floored box
                // still fits in the gap.
                let w_floor = extras.max(min_c).max(min_w.unwrap_or(0.0));
                let cannot_fit = match specified_w {
                    Some(w) => {
                        // Border box must fit in the gap beside
                        // the float(s) and must not overlap a
                        // line-end float; overflowing the
                        // containing block on the line-start
                        // side (negative margin, no float there)
                        // is fine.
                        w > avail + 0.5
                            || (end_float
                                && x_start_cand + w > gap_end_edge + 0.5)
                    }
                    None => {
                        // Negative margins inflate the equation
                        // width; interoperable behaviour absorbs
                        // them up to the space beside the float
                        // and pushes the box below only when the
                        // total negative margin exceeds that
                        // space (floats-wrap-bfc-with-margin).
                        let neg_inflates = margin_l + margin_r < -avail - 0.5;
                        neg_inflates
                            || x_start_cand + w_auto.max(w_floor) > gap_end_edge + 0.5
                    }
                };
                if !cannot_fit {
                    // calculate_layout fills dims.width - margins;
                    // choose dims so the filled width is the
                    // space beside the float (margin on the
                    // float side absorbed).
                    let w_beside = match specified_w {
                        Some(w) => w,
                        None => w_auto.max(w_floor),
                    };
                    bfc_x_offset = Some(if rtl {
                        content_w - x_start_cand - w_beside
                    } else {
                        x_start_cand
                    });
                    bfc_dims_w = Some(w_beside + margin_l + margin_r);
                    break;
                }
                // Push below the shallowest overlapping float and
                // retry (another float may still be beside us).
                match overlap_bottom {
                    Some(bottom) if bottom > cursor + gap_estimate => {
                        cursor = bottom - gap_estimate;
                    }
                    _ => break,
                }
            }
        }
        let avail_w = (content_w - bfc_left - bfc_right).max(0.0);
        let dims = Dimensions::child(
            bfc_forced_w
                .map(|w| w + b.children[i].margin.horizontal())
                .unwrap_or_else(|| bfc_dims_w.unwrap_or(avail_w)),
            child_height_basis,
        );
        let parent_collapse_top = !establishes_bfc(b)
            && b.border.top == 0.0 && b.padding.top == 0.0;
        let child = &mut b.children[i];
        // Margin collapsing between block siblings; first child
        // collapses through the parent when nothing separates
        // them (no border/padding/BFC on the parent).
        let collapse_through_top = prev_bottom_margin.is_none()
            && parent_collapse_top;
        let _ = collapse_through_top;
        let gap = gap_estimate;
        child.y = cursor + gap;
        if !establishes_bfc(child) {
            let mut clear_left = nested_float_left;
            let mut clear_right = nested_float_right;
            for f in &floats {
                match f.side {
                    Float::Left => clear_left = clear_left.max(f.y_end),
                    Float::Right => clear_right = clear_right.max(f.y_end),
                    Float::None => {}
                }
            }
            child.float_clear_left = (clear_left - child.y).max(0.0);
            child.float_clear_right = (clear_right - child.y).max(0.0);
        }
        child.x = content_x + bfc_x_offset.unwrap_or(bfc_left);
        let provisional_x = child.x;
        let child_abs = (abs_pos.0 + child.x, abs_pos.1 + child.y);
        let inh = floats_for_child(
            &floats, content_x, child.x, child.y, child,
        );
        calculate_layout(child, &dims, ctx, abs_cb, child_abs, &inh);
        // Horizontal placement incl. auto margins / specified
        // width (auto inline-start margin never negative:
        // see auto_margin_offset).
        let mut x = match bfc_x_offset {
            Some(off) => content_x + off,
            None => content_x + bfc_left + child.margin.left,
        };
        x += auto_margin_offset(child, avail_w, b.styles.direction_rtl);
        child.x = match bfc_forced_x {
            Some(off) => content_x + off,
            None => x,
        };
        if child_is_bfc && bfc_attempts <= floats.len() + 2 {
            let rect_x = child.x - content_x;
            let rect_y = child.y;
            let rect_r = rect_x + child.width;
            let rect_b = rect_y + child.height;
            let overlapping: Vec<FloatBox> = floats
                .iter()
                .filter(|f| {
                    f.width > 0.5 && f.y_end - f.y_start > 0.5
                        && rect_x < f.x + f.width - 0.5
                        && rect_r > f.x + 0.5
                        && rect_y < f.y_end - 0.5
                        && rect_b > f.y_start + 0.5
                })
                .copied()
                .collect();
            if !overlapping.is_empty() {
                let margin_l = child.margin.left;
                let margin_r = child.margin.right;
                let child_w = child.width;
                let auto_w = child.styles.width.is_none()
                    || matches!(
                        child.styles.width.as_ref()
                            .and_then(|raw| sizing_keyword(raw)),
                        Some(SizingKw::Stretch(_))
                    );
                let min_c = if auto_w {
                    min_content_width_raw(child, None, None, ctx)
                } else {
                    0.0
                };
                if auto_w {
                    // Narrow to the gap between the floats that
                    // overlap the box vertically (a deeper float
                    // may intrude below the top edge, where the
                    // initial avoidance did not see it), if that
                    // still fits the min-content width. The left
                    // edge stays where avoidance placed it unless
                    // a left float intrudes deeper; a negative
                    // margin already absorbed at the gap edge
                    // does not reappear in the narrowed width.
                    let mut left_bound: Option<f32> = None;
                    let mut right_bound: Option<f32> = None;
                    for f in &floats {
                        if f.y_end - f.y_start > 0.5
                            && rect_y < f.y_end - 0.5
                            && rect_b > f.y_start + 0.5
                        {
                            // Zero-width floats bound the
                            // narrowed box too (their margin
                            // box edge is a line the border
                            // box stops at once a nonzero
                            // float forces narrowing).
                            match f.side {
                                Float::Left => {
                                    left_bound = Some(
                                        left_bound
                                            .map(|v: f32| v.max(f.x + f.width))
                                            .unwrap_or(f.x + f.width),
                                    )
                                }
                                Float::Right => {
                                    right_bound = Some(
                                        right_bound
                                            .map(|v: f32| v.min(f.x))
                                            .unwrap_or(f.x),
                                    )
                                }
                                Float::None => {}
                            }
                        }
                    }
                    let cand_x = match left_bound {
                        Some(lb) => lb.max(margin_l),
                        None => rect_x,
                    };
                    let right_edge = match right_bound {
                        Some(rb) => rb,
                        None => content_w - margin_r.max(0.0),
                    };
                    let space = right_edge - cand_x;
                    if space < child_w - 0.5
                        && space >= min_c - 0.5
                        && space > 0.0
                    {
                        bfc_forced_w = Some(space);
                        bfc_forced_x = Some(cand_x);
                        continue;
                    }
                }
                // Shift beside an overlapping float if the box
                // fits there (e.g. negative margin-top pulled
                // its top above the float).
                let mut shifted = false;
                for f in &overlapping {
                    let cand_x = match f.side {
                        Float::Left => (f.x + f.width).max(margin_l),
                        Float::Right => f.x - child_w - margin_r,
                        Float::None => continue,
                    };
                    if cand_x < -0.5
                        || cand_x + child_w > content_w + 0.5
                    {
                        continue;
                    }
                    let overlaps = floats.iter().any(|g| {
                        g.width > 0.5
                            && cand_x < g.x + g.width - 0.5
                            && cand_x + child_w > g.x + 0.5
                            && rect_y < g.y_end - 0.5
                            && rect_b > g.y_start + 0.5
                    });
                    if !overlaps {
                        child.x = content_x + cand_x;
                        shifted = true;
                        break;
                    }
                }
                if shifted {
                    // fall through to accept
                } else {
                // Push below the shallowest overlapping float.
                let bottom = overlapping
                    .iter()
                    .map(|f| f.y_end)
                    .fold(f32::MAX, f32::min);
                if bottom > rect_y + 0.5 {
                    cursor = bottom - gap_estimate;
                    bfc_forced_w = None;
                    bfc_forced_x = None;
                    continue;
                }
                }
            }
        }
        shift_escaping_abspos(child, child.x - provisional_x, 0.0);
        set_marker_float_offset(child, &floats, content_x);
        cursor = child.y + child.height;
        if child.float_bottom_left > 0.0 {
            nested_float_left =
                nested_float_left.max(child.y + child.float_bottom_left);
        }
        if child.float_bottom_right > 0.0 {
            nested_float_right =
                nested_float_right.max(child.y + child.float_bottom_right);
        }
        prev_bottom_margin = Some(
            effective_margin_bottom(child, content_w, child_height_basis, ctx));
        let child_ref = &b.children[i];
        merge_escaping(&mut floats, child_ref, content_x);
        break;
        }
        prev_inline = None;
        seen_content = true;
        i += 1;
    }
    let collapse_through_bottom = !establishes_bfc(b)
        && b.border.bottom == 0.0 && b.padding.bottom == 0.0
        && definite_height.is_none();
    let mut content_height = cursor - content_y
        + if collapse_through_bottom {
            0.0
        } else {
            prev_bottom_margin.unwrap_or(0.0)
        };
    // A BFC contains the floats in its own context (not
    // inherited uncle floats). A non-BFC box does not contain
    // floats: they escape to the ancestor BFC (escaping_floats,
    // for line boxes / BFC avoidance / placement) and their
    // bottoms propagate for clearance (float_bottom_*).
    if own_bfc {
        for f in &floats[inherited_len..] {
            content_height = content_height.max(f.y_end - content_y);
        }
        b.escaping_floats = Vec::new();
        b.float_bottom_left = 0.0;
        b.float_bottom_right = 0.0;
    } else {
        b.escaping_floats = floats
            .iter()
            .map(|f| FloatBox { x: f.x + content_x, ..*f })
            .collect();
        let mut left = nested_float_left;
        let mut right = nested_float_right;
        for f in &floats {
            match f.side {
                Float::Left => left = left.max(f.y_end),
                Float::Right => right = right.max(f.y_end),
                Float::None => {}
            }
        }
        b.float_bottom_left = left;
        b.float_bottom_right = right;
    }
    // Track scroll extent.
    let mut scroll_w = content_w;
    for child in &b.children {
        if child.box_type != BoxType::None {
            scroll_w = scroll_w.max(child.x - content_x + child.width);
        }
    }
    b.scroll_width = scroll_w;
    content_height.max(0.0)
}



// ---------------------------------------------------------------------
// Vertical writing-mode block layout
// ---------------------------------------------------------------------

/// Block layout for vertical-rl/lr and sideways-rl/lr
/// containers: block-level children stack along the horizontal
/// block axis (right-to-left for *-rl), inline runs form
/// vertical lines (columns) that progress along the block
/// axis. Returns the content inline size (height extent).
fn layout_vertical_block(
    b: &mut LayoutBox,
    definite_height: Option<f32>,
    ctx: &Ctx,
    abs_cb: AbsCb,
    abs_pos: (f32, f32),
) -> f32 {
    split_text_children(b);
    let content_x = b.border.left + b.padding.left;
    let content_y = b.border.top + b.padding.top;
    let content_w = b.content_width;
    let content_h_def = definite_height.map(|h| (h - extras_h(b)).max(0.0));
    let block_rtl = b.styles.block_rtl();
    let bottom_to_top = b.styles.inline_bottom_to_top();
    // Used block size from the block-start edge.
    let mut cursor = 0.0f32;
    let mut extent = 0.0f32;
    // Floats in logical coordinates: (inline_start_side,
    // block_offset, inline_offset, block_size, inline_size),
    // offsets measured from the block-start / inline-start
    // edges. In a vertical writing mode float:left floats to
    // the physical top and float:right to the physical bottom
    // (the physical values map through the writing mode, not
    // direction: flexbox-writing-mode-011's reference floats
    // left in an ltr container, 012's floats right in an rtl
    // one, both stacking from the inline-start edge); floats
    // stack along the inline axis in a column at the
    // block-start edge, wrapping to the next column when the
    // inline size is exhausted.
    let mut floats: Vec<(bool, f32, f32, f32, f32)> = Vec::new();
    // Placed float children, for final inline placement when
    // the container inline size is indefinite:
    // (child index, block_offset, inline_offset).
    let mut placed_floats: Vec<(usize, f32, f32)> = Vec::new();
    // Block children to shift to the inline-start (bottom)
    // edge once an indefinite inline size is known.
    let mut bottom_pack: Vec<usize> = Vec::new();
    let mut i = 0usize;
    while i < b.children.len() {
        if b.children[i].box_type == BoxType::None {
            i += 1;
            continue;
        }
        if b.children[i].is_out_of_flow() {
            let x = if block_rtl {
                content_x + content_w - cursor
            } else {
                content_x + cursor
            };
            b.children[i].static_pos = Some((x, content_y));
            i += 1;
            continue;
        }
        if b.children[i].styles.float != Float::None {
            // Physical top side is float:left; that is the
            // inline-start side unless the inline progression
            // is bottom-to-top.
            let top_side = b.children[i].styles.float == Float::Left;
            let start_side = top_side != bottom_to_top;
            let clear = b.children[i].styles.clear.clone();
            let dims = Dimensions {
                width: content_w,
                height: content_h_def,
                forced_width: None,
                forced_height: None,
                shrink: true,
                indefinite_height: false,
                pct_max_only: false,
            };
            let child = &mut b.children[i];
            child.x = content_x;
            child.y = content_y;
            let child_abs = (abs_pos.0 + content_x, abs_pos.1 + content_y);
            calculate_layout(child, &dims, ctx, abs_cb, child_abs, &[]);
            let dv = child.width + child.margin.horizontal();
            let du = child.height + child.margin.vertical();
            // Clearance: clear:left clears top floats,
            // clear:right bottom floats (physical sides, as
            // with float itself).
            let mut u0 = 0.0f32;
            let mut u_limit = content_h_def.unwrap_or(f32::INFINITY);
            for f in &floats {
                let f_top = f.0 != bottom_to_top;
                if (clear == "left" && f_top)
                    || (clear == "right" && !f_top)
                    || clear == "both"
                {
                    if f.0 {
                        u0 = u0.max(f.2 + f.4);
                    } else {
                        u_limit = u_limit.min(f.2);
                    }
                }
            }
            // As close to the block-start edge as possible,
            // then as close to its inline side as possible:
            // try each existing column, then a fresh column
            // past the widest float so far.
            let mut v_candidates: Vec<f32> = vec![cursor];
            for f in &floats {
                if f.1 + f.3 > cursor {
                    v_candidates.push(f.1 + f.3);
                }
            }
            v_candidates.sort_by(|a, b| a.partial_cmp(b).unwrap());
            v_candidates.dedup();
            let mut placed: Option<(f32, f32)> = None;
            for &v in &v_candidates {
                let mut u_start = u0;
                let mut u_end = u_limit;
                for f in &floats {
                    if v < f.1 + f.3 - 0.5 && v + dv > f.1 + 0.5 {
                        if f.0 {
                            u_start = u_start.max(f.2 + f.4);
                        } else {
                            u_end = u_end.min(f.2);
                        }
                    }
                }
                if du <= u_end - u_start + 0.5
                    || v == *v_candidates.last().unwrap()
                {
                    let u = if start_side {
                        u_start
                    } else if u_end.is_finite() {
                        (u_end - du).max(u_start)
                    } else {
                        u_start
                    };
                    placed = Some((v, u));
                    break;
                }
            }
            let (v, u) = placed.unwrap_or((cursor, u0));
            floats.push((start_side, v, u, dv, du));
            placed_floats.push((i, v, u));
            extent = extent.max(u + du);
            i += 1;
            continue;
        }
        // Non-float content after floats starts past the float
        // columns in the block axis rather than overlapping
        // them (line-box shortening around vertical floats is
        // not modelled; this keeps the previous no-overlap
        // approximation for following content).
        // A whitespace-only inline run between floats is not
        // content and must not end the float column.
        let meaningful = if b.children[i].is_inline_level() {
            let mut j = i;
            let mut any = false;
            while j < b.children.len()
                && b.children[j].box_type != BoxType::None
                && !b.children[j].is_out_of_flow()
                && b.children[j].styles.float == Float::None
                && b.children[j].is_inline_level()
            {
                if !is_whitespace_text(&b.children[j]) {
                    any = true;
                }
                j += 1;
            }
            any
        } else {
            true
        };
        if meaningful && !floats.is_empty() {
            let float_block_extent = floats
                .iter()
                .map(|f| f.1 + f.3)
                .fold(0.0f32, f32::max);
            cursor = cursor.max(float_block_extent);
        }
        if b.children[i].is_inline_level() {
            let start = i;
            while i < b.children.len()
                && b.children[i].box_type != BoxType::None
                && !b.children[i].is_out_of_flow()
                && b.children[i].styles.float == Float::None
                && b.children[i].is_inline_level()
            {
                i += 1;
            }
            let (used_w, run_extent) = layout_vertical_inline_run(
                b, start, i, content_x, content_y, content_w,
                content_h_def, cursor, ctx, abs_cb, abs_pos,
            );
            cursor += used_w;
            extent = extent.max(run_extent);
            continue;
        }
        // Block-level child.
        let child_is_vertical = b.children[i].styles.is_vertical();
        let forced_height = if child_is_vertical
            && b.children[i].styles.height.is_none()
        {
            content_h_def.map(|h| {
                (h - margin_estimate_v(&b.children[i], ctx)).max(0.0)
            })
        } else {
            None
        };
        let dims = Dimensions {
            width: content_w,
            height: content_h_def,
            forced_width: None,
            forced_height,
            shrink: true,
            indefinite_height: false,
                    pct_max_only: false,
        };
        let child = &mut b.children[i];
        child.x = content_x;
        child.y = content_y;
        let child_abs = (abs_pos.0 + content_x, abs_pos.1 + content_y);
        calculate_layout(child, &dims, ctx, abs_cb, child_abs, &[]);
        child.x = if block_rtl {
            content_x + content_w - cursor - child.margin.right - child.width
        } else {
            content_x + cursor + child.margin.left
        };
        // Inline-axis placement: pack against the inline-start
        // edge (bottom when the inline progression is
        // bottom-to-top, e.g. direction:rtl in vertical-lr --
        // flexbox-writing-mode-015 reference), with auto
        // margins absorbing leftover definite inline size.
        let leftover = content_h_def
            .map(|h| (h - child.height - child.margin.vertical()).max(0.0))
            .unwrap_or(0.0);
        if child.margin_auto_top || child.margin_auto_bottom {
            child.y = content_y + child.margin.top
                + if child.margin_auto_top && child.margin_auto_bottom {
                    leftover / 2.0
                } else if child.margin_auto_top {
                    leftover
                } else {
                    0.0
                };
        } else if bottom_to_top {
            match content_h_def {
                Some(h) => {
                    child.y = content_y + h - child.margin.bottom - child.height;
                }
                None => {
                    child.y = content_y + child.margin.top;
                    bottom_pack.push(i);
                }
            }
        } else {
            child.y = content_y + child.margin.top;
        }
        cursor += child.width + child.margin.horizontal();
        extent = extent.max(child.height + child.margin.vertical());
        i += 1;
    }
    // Final inline placement of floats (and bottom-packed
    // block children) now the inline size is known.
    let inline_size = content_h_def.unwrap_or(extent);
    for (idx, v, u) in placed_floats {
        let child = &mut b.children[idx];
        child.x = if block_rtl {
            content_x + content_w - v - child.margin.horizontal() - child.width
                + child.margin.left
        } else {
            content_x + v + child.margin.left
        };
        child.y = if bottom_to_top {
            content_y + inline_size - u - child.margin.vertical() - child.height
                + child.margin.top
        } else {
            content_y + u + child.margin.top
        };
    }
    if content_h_def.is_none() {
        for idx in bottom_pack {
            let child = &mut b.children[idx];
            child.y = content_y + extent - child.margin.bottom - child.height;
        }
    }
    let float_block_extent = floats
        .iter()
        .map(|f| f.1 + f.3)
        .fold(0.0f32, f32::max);
    b.scroll_width = cursor.max(float_block_extent).max(content_w);
    extent
}

/// One inline formatting context inside a vertical container:
/// atoms stack along the inline axis (top-to-bottom, or
/// bottom-to-top), lines are columns progressing along the
/// block axis from `cursor` (used block size so far).
/// Returns (used block size, inline extent).
#[allow(clippy::too_many_arguments)]
fn layout_vertical_inline_run(
    b: &mut LayoutBox,
    start: usize,
    end: usize,
    content_x: f32,
    content_y: f32,
    content_w: f32,
    content_h_def: Option<f32>,
    cursor: f32,
    ctx: &Ctx,
    abs_cb: AbsCb,
    abs_pos: (f32, f32),
) -> (f32, f32) {
    // Lay out atoms. Text atoms: width = line height (line
    // thickness), height = advance along the inline axis.
    for i in start..end {
        let child = &mut b.children[i];
        if child.tag == "br" {
            child.width = child.styles.line_height(ctx);
            child.height = 0.0;
            child.content_width = child.width;
            child.content_height = 0.0;
            continue;
        }
        if child.text.is_some() {
            let text = child.text.clone().unwrap_or_default();
            child.height = text_width(child, &text);
            child.width = child.styles.line_height(ctx);
            child.content_width = child.width;
            child.content_height = child.height;
            continue;
        }
        let dims = Dimensions::shrink(content_w, content_h_def);
        child.x = content_x;
        child.y = content_y;
        calculate_layout(
            child, &dims, ctx, abs_cb,
            (abs_pos.0 + content_x, abs_pos.1 + content_y),
            &[],
        );
    }
    let nowrap = matches!(b.styles.white_space, WhiteSpace::Nowrap | WhiteSpace::Pre);
    // Build lines: (atom indices, inline length, thickness).
    let mut lines: Vec<(Vec<usize>, f32, f32)> = Vec::new();
    let mut line: Vec<usize> = Vec::new();
    let mut line_len = 0.0f32;
    let mut line_thick = 0.0f32;
    let mut i = start;
    while i < end {
        let child = &b.children[i];
        if child.tag == "br" {
            lines.push((
                core::mem::take(&mut line),
                line_len,
                line_thick.max(child.width),
            ));
            line_len = 0.0;
            line_thick = 0.0;
            i += 1;
            continue;
        }
        let is_space = child.text.as_deref() == Some(" ");
        let atom_len = child.height + child.margin.vertical();
        if !nowrap && !line.is_empty() && !is_space {
            if let Some(h) = content_h_def {
                if line_len + atom_len > h + 0.5 {
                    lines.push((
                        core::mem::take(&mut line),
                        line_len,
                        line_thick,
                    ));
                    line_len = 0.0;
                    line_thick = 0.0;
                    continue;
                }
            }
        }
        if line.is_empty() && is_space {
            b.children[i].height = 0.0;
            b.children[i].content_height = 0.0;
            i += 1;
            continue;
        }
        line_len += atom_len;
        line_thick = line_thick
            .max(child.width + child.margin.horizontal());
        line.push(i);
        i += 1;
    }
    if !line.is_empty() {
        lines.push((line, line_len, line_thick));
    }
    if lines.is_empty() {
        return (0.0, 0.0);
    }
    let extent = lines.iter().map(|l| l.1).fold(0.0f32, f32::max);
    let inline_size = content_h_def.unwrap_or(extent);
    let block_rtl = b.styles.block_rtl();
    let bottom_to_top = b.styles.inline_bottom_to_top();
    let align = b.styles.text_align;
    let mut used_w = 0.0f32;
    let line_count = lines.len();
    for (li, (atoms, length, thick)) in lines.into_iter().enumerate() {
        // Trim trailing space from the length.
        let mut length = length;
        if let Some(&last) = atoms.last() {
            if b.children[last].text.as_deref() == Some(" ") {
                length -= b.children[last].height;
            }
        }
        let thick = thick.max(if atoms.iter().any(|&a| b.children[a].text.is_some()) {
            b.styles.line_height(ctx)
        } else {
            0.0
        });
        let line_x = if block_rtl {
            content_x + content_w - cursor - used_w - thick
        } else {
            content_x + cursor + used_w
        };
        // Inline-axis alignment offset from the inline-start.
        let leftover = (inline_size - length).max(0.0);
        let start_offset = match align {
            TextAlign::Center => leftover / 2.0,
            TextAlign::End | TextAlign::Right => leftover,
            TextAlign::Start | TextAlign::Left | TextAlign::Justify => 0.0,
        };
        let space_count = atoms
            .iter()
            .filter(|&&a| b.children[a].text.as_deref() == Some(" "))
            .count();
        let justify_extra = if align == TextAlign::Justify
            && li + 1 < line_count
            && space_count > 0
        {
            leftover / space_count as f32
        } else {
            0.0
        };
        let mut offset = start_offset;
        for &a in &atoms {
            let child = &mut b.children[a];
            let atom_len = child.height + child.margin.vertical();
            // Centre the atom across the line thickness.
            child.x = line_x
                + (thick - child.width - child.margin.horizontal()) / 2.0
                + child.margin.left;
            child.y = if bottom_to_top {
                content_y + inline_size - offset - atom_len
                    + child.margin.top
            } else {
                content_y + offset + child.margin.top
            };
            offset += atom_len;
            if child.text.as_deref() == Some(" ") {
                offset += justify_extra;
            }
        }
        used_w += thick;
    }
    (used_w, extent)
}

// ---------------------------------------------------------------------
// Multi-column layout
// ---------------------------------------------------------------------

/// Fragmentation state for one multicol segment. Content is
/// first laid out in a single column at the column width
/// (normal block layout), then boxes are mapped into columns:
/// splittable block boxes become per-column fragments (emitted
/// flattened, in document order, as direct children of the
/// multicol container), unbreakable boxes and line groups move
/// whole to the next column. Coordinates here: `single_y` is a
/// box's top in the single-column layout relative to the
/// segment top; `single_x` is relative to the content-left.
struct Columnizer {
    col_h: f32,
    col_w: f32,
    gap: f32,
    content_x: f32,
    content_y: f32,
    seg_y: f32,
    total_w: f32,
    rtl: bool,
    col: usize,
    /// single_y that maps to the current column's top.
    col_top: f32,
    max_bottom: f32,
    pending_break: bool,
    max_col: usize,
    in_float: bool,
}

impl Columnizer {
    fn col_x(&self, col: usize) -> f32 {
        if self.rtl {
            self.content_x + self.total_w - (col as f32 + 1.0) * self.col_w
                - col as f32 * self.gap
        } else {
            self.content_x + col as f32 * (self.col_w + self.gap)
        }
    }
    fn advance(&mut self, at_single_y: f32) {
        self.col += 1;
        self.max_col = self.max_col.max(self.col);
        self.col_top = at_single_y;
        self.pending_break = false;
    }
    fn columns_used(&self) -> usize {
        self.max_col.max(self.col) + 1
    }

    fn place_siblings(
        &mut self,
        children: Vec<LayoutBox>,
        single_x_base: f32,
        single_y_base: f32,
        direct: bool,
        out: &mut Vec<LayoutBox>,
    ) {
        let i = 0usize;
        let mut children = children;
        while i < children.len() {
            // Group consecutive inline-level boxes whose vertical
            // intervals overlap (one line): the line moves whole.
            if is_whitespace_text(&children[i]) {
                children.remove(i);
                continue;
            }
            if children[i].is_inline_level()
                && !children[i].is_out_of_flow()
                && children[i].styles.float == Float::None
                && children[i].box_type != BoxType::None
            {
                let top = children[i].y;
                let mut bottom = top + children[i].height;
                let mut j = i + 1;
                while j < children.len()
                    && children[j].is_inline_level()
                    && !children[j].is_out_of_flow()
                    && children[j].styles.float == Float::None
                    && children[j].box_type != BoxType::None
                    && children[j].y < bottom - 0.5
                {
                    bottom = bottom.max(children[j].y + children[j].height);
                    j += 1;
                }
                let group_top = single_y_base + top;
                let group_h = bottom - top;
                if self.pending_break {
                    self.advance(group_top);
                }
                let mut y_in_col = group_top - self.col_top;
                if y_in_col >= self.col_h - 0.01 && group_h > 0.0 {
                    let shift = self.col_top - self.col as f32 * self.col_h;
                    let pos = (group_top + shift).max(0.0);
                    let target = if self.col_h > 0.0 {
                        floor_f32(pos / self.col_h) as usize
                    } else {
                        self.col + 1
                    };
                    if target > self.col {
                        self.col = target;
                        self.max_col = self.max_col.max(target);
                        self.col_top = target as f32 * self.col_h + shift;
                        y_in_col = group_top - self.col_top;
                    }
                }
                if group_h > 0.5
                    && y_in_col > 0.5
                    && y_in_col + group_h > self.col_h + 0.5
                    && group_h <= self.col_h + 0.5
                {
                    self.advance(group_top);
                }
                for child in children.drain(i..j) {
                    let single_y = single_y_base + child.y;
                    let single_x = single_x_base + child.x;
                    self.place_box(child, single_x, single_y, direct, out);
                }
                continue;
            }
            let child = children.remove(i);
            let single_y = single_y_base + child.y;
            let single_x = single_x_base + child.x;
            self.place_box(child, single_x, single_y, direct, out);
        }
    }

    fn place_box(
        &mut self,
        mut child: LayoutBox,
        single_x: f32,
        single_y: f32,
        direct: bool,
        out: &mut Vec<LayoutBox>,
    ) {
        if child.box_type == BoxType::None {
            return;
        }
        if child.is_out_of_flow() {
            if direct {
                // Static position mapped into the current column;
                // layout_out_of_flow places it after we return.
                if let Some((sx, sy)) = child.static_pos {
                    child.static_pos = Some((
                        self.col_x(self.col) + (sx - self.content_x),
                        self.seg_y + (sy - self.content_y - self.col_top),
                    ));
                }
                out.push(child);
            } else {
                // Already positioned in single-column coords;
                // map it and pin it so the multicol container's
                // out-of-flow pass does not re-place it.
                child.x = self.col_x(self.col) + single_x;
                child.y = self.seg_y + (single_y - self.col_top);
                child.styles.position = Position::Static;
                out.push(child);
            }
            return;
        }
        if child.styles.float != Float::None && !self.in_float {
            // Parallel box: fragment it from its own single_y
            // without disturbing the sequential flow state
            // (sibling floats start at the same single_y).
            let saved = (self.col, self.col_top, self.pending_break);
            let shift = self.col_top - self.col as f32 * self.col_h;
            let pos = (single_y + shift).max(0.0);
            self.col = if self.col_h > 0.0 {
                floor_f32(pos / self.col_h) as usize
            } else {
                0
            };
            self.max_col = self.max_col.max(self.col);
            self.col_top = self.col as f32 * self.col_h + shift;
            self.pending_break = false;
            self.in_float = true;
            self.place_box(child, single_x, single_y, direct, out);
            self.in_float = false;
            let reached = self.col;
            self.max_col = self.max_col.max(reached);
            self.col = saved.0;
            self.col_top = saved.1;
            self.pending_break = saved.2;
            return;
        }
        let break_before = matches!(
            child.styles.break_before.as_str(),
            "column" | "always" | "page" | "all"
        );
        let break_after = matches!(
            child.styles.break_after.as_str(),
            "column" | "always" | "page" | "all"
        );
        if (break_before || self.pending_break)
            && single_y - self.col_top > 0.5
        {
            self.advance(single_y);
        }
        self.pending_break = false;
        let mut y_in_col = single_y - self.col_top;
        if y_in_col >= self.col_h - 0.01 && child.height > 0.0 {
            // Jump straight to the column this single_y maps
            // to (clearance can skip whole columns).
            let shift = self.col_top - self.col as f32 * self.col_h;
            let pos = (single_y + shift).max(0.0);
            let target = if self.col_h > 0.0 {
                floor_f32(pos / self.col_h) as usize
            } else {
                self.col + 1
            };
            if target > self.col {
                self.col = target;
                self.max_col = self.max_col.max(target);
                self.col_top = target as f32 * self.col_h + shift;
                y_in_col = single_y - self.col_top;
            } else {
                self.advance(single_y);
                y_in_col = 0.0;
            }
        }
        let unbreakable = child.styles.break_inside_avoid
            || child.text.is_some()
            || child.control.is_some()
            || child.svg.is_some()
            || child.image.is_some()
            || matches!(
                child.box_type,
                BoxType::Flex
                    | BoxType::InlineFlex
                    | BoxType::Grid
                    | BoxType::InlineGrid
                    | BoxType::Table
                    | BoxType::InlineTable
                    | BoxType::InlineBlock
            )
            || child.styles.overflow_x != Overflow::Visible
            || child.styles.overflow_y != Overflow::Visible;
        if unbreakable {
            if y_in_col > 0.5
                && y_in_col + child.height > self.col_h + 0.5
                && child.height <= self.col_h + 0.5
            {
                self.advance(single_y);
                y_in_col = 0.0;
            }
            child.x = self.col_x(self.col) + single_x;
            child.y = self.seg_y + y_in_col;
            self.max_bottom = self.max_bottom.max(y_in_col + child.height);
            out.push(child);
        } else {
            // Splittable block: place children first (they drive
            // column advances), then emit this box's fragments
            // before them so backgrounds paint underneath.
            let start_col = self.col;
            let start_y_in_col = y_in_col.max(0.0);
            let insert_at = out.len();
            let grandchildren = core::mem::take(&mut child.children);
            // Grandchild single_x: relative to this box's
            // border-box left, which sits at single_x.
            self.place_siblings(
                grandchildren,
                single_x,
                single_y,
                false,
                out,
            );
            let end_col = self.col;
            let end_y_in_col = single_y + child.height - self.col_top;
            let mut fragments: Vec<LayoutBox> = Vec::new();
            let mut col = start_col;
            // The box's own height still to slice across
            // columns. Descendants that overflow the box
            // (floats escaping a height:auto container) reach
            // later columns without stretching this box's
            // fragments: its background paints only where the
            // box itself is. The exception is an unbreakable
            // descendant moved past the box's end into the
            // last column, where the fragment extends to it.
            let mut remaining = child.height.max(0.0);
            loop {
                let frag_top = if col == start_col {
                    start_y_in_col
                } else {
                    0.0
                };
                let avail = (self.col_h - frag_top).max(0.0);
                let (frag_h, is_last) = if col < end_col {
                    let h = remaining.min(avail);
                    remaining = (remaining - h).max(0.0);
                    (h, false)
                } else {
                    let rem = if end_y_in_col < 0.0 {
                        // An unbreakable descendant moved to
                        // this column past the box's own end:
                        // the fragment extends to its bottom.
                        (self.max_bottom - frag_top).max(remaining)
                    } else {
                        remaining
                    };
                    if rem <= avail + 0.01 {
                        (rem, true)
                    } else {
                        remaining = rem - avail;
                        (avail, false)
                    }
                };
                let mut frag = child.clone_box_shallow();
                frag.x = self.col_x(col) + single_x;
                frag.y = self.seg_y + frag_top;
                frag.width = child.width;
                frag.height = frag_h;
                frag.content_width = child.content_width;
                frag.content_height = (frag_h - extras_h(&child)).max(0.0);
                frag.padding = child.padding;
                frag.border = child.border;
                frag.margin = child.margin;
                frag.attrs = child.attrs.clone();
                frag.image = child.image.clone();
                frag.control = child.control.clone();
                frag.svg = child.svg.clone();
                frag.text = child.text.clone();
                frag.scroll_width = child.scroll_width;
                frag.scroll_height = child.scroll_height;
                if col == start_col {
                    frag.list_marker = child.list_marker.clone();
                }
                let is_first = col == start_col;
                if !is_first {
                    frag.border.top = 0.0;
                    frag.padding.top = 0.0;
                    frag.margin.top = 0.0;
                }
                if !is_last {
                    frag.border.bottom = 0.0;
                    frag.padding.bottom = 0.0;
                    frag.margin.bottom = 0.0;
                }
                self.max_bottom = self.max_bottom.max(frag_top + frag_h);
                fragments.push(frag);
                if is_last {
                    if col > end_col {
                        // Leaf slicing ran into extra columns:
                        // following siblings continue there.
                        self.col = col;
                        self.max_col = self.max_col.max(col);
                        self.col_top = single_y + child.height
                            - (frag_top + frag_h);
                    }
                    break;
                }
                col += 1;
                if col > end_col + 256 {
                    break;
                }
            }
            for (k, frag) in fragments.into_iter().enumerate() {
                out.insert(insert_at + k, frag);
            }
        }
        if break_after {
            self.pending_break = true;
        }
    }
}

/// Column count / used column width from the multicol
/// properties and the content width.
fn multicol_geometry(
    b: &LayoutBox,
    content_w: f32,
    ctx: &Ctx,
) -> (usize, f32, f32) {
    let gap = match &b.styles.column_gap {
        Some(raw) => eval(raw, content_w, b.styles.font_size, ctx)
            .unwrap_or(b.styles.font_size),
        // column-gap: normal is 1em in multicol (0 in flex/grid).
        None => b.styles.font_size,
    }
    .max(0.0);
    let count = b.styles.column_count.map(|n| n.max(1) as usize);
    let width = b
        .styles
        .column_width
        .as_ref()
        .and_then(|raw| eval(raw, content_w, b.styles.font_size, ctx))
        .filter(|w| *w > 0.0);
    let n = match (count, width) {
        (Some(c), Some(w)) => {
            let by_width =
                floor_f32((content_w + gap) / (w + gap)).max(1.0) as usize;
            c.min(by_width).max(1)
        }
        (Some(c), None) => c,
        (None, Some(w)) => {
            floor_f32((content_w + gap) / (w + gap)).max(1.0) as usize
        }
        (None, None) => 1,
    };
    let col_w = ((content_w - (n as f32 - 1.0) * gap) / n as f32).max(1.0);
    (n, col_w, gap)
}

fn layout_multicol(
    b: &mut LayoutBox,
    definite_height: Option<f32>,
    ctx: &Ctx,
    abs_cb: AbsCb,
    abs_pos: (f32, f32),
) -> f32 {
    let content_x = b.border.left + b.padding.left;
    let content_y = b.border.top + b.padding.top;
    let content_w = b.content_width;
    let (n, col_w, gap) = multicol_geometry(b, content_w, ctx);
    if n <= 1 && !b.children.iter().any(|c| c.styles.column_span_all) {
        return layout_block_children(b, definite_height, ctx, abs_cb, abs_pos, &[], definite_height.map(|h| (h - extras_h(b)).max(0.0)));
    }
    let definite_content_h =
        definite_height.map(|h| (h - extras_h(b)).max(0.0));
    // Partition into column segments and spanners.
    enum Segment {
        Columns(Vec<LayoutBox>),
        Spanner(LayoutBox),
    }
    let mut segments: Vec<Segment> = Vec::new();
    let mut current: Vec<LayoutBox> = Vec::new();
    for child in core::mem::take(&mut b.children) {
        if child.styles.column_span_all
            && !child.is_inline_level()
            && !child.is_out_of_flow()
        {
            if !current.is_empty() {
                segments.push(Segment::Columns(core::mem::take(&mut current)));
            }
            segments.push(Segment::Spanner(child));
        } else {
            current.push(child);
        }
    }
    if !current.is_empty() || segments.is_empty() {
        segments.push(Segment::Columns(current));
    }
    let rtl = b.styles.direction_rtl;
    let mut out: Vec<LayoutBox> = Vec::new();
    let mut seg_y = content_y;
    let mut total_h = 0.0f32;
    for segment in segments {
        match segment {
            Segment::Spanner(spanner) => {
                b.children = vec![spanner];
                b.content_width = content_w;
                let h = layout_block_children(
                    b,
                    definite_height,
                    ctx,
                    abs_cb,
                    abs_pos,
                    &[],
                    definite_content_h,
                );
                for mut child in core::mem::take(&mut b.children) {
                    child.y += seg_y - content_y;
                    out.push(child);
                }
                seg_y += h;
                total_h += h;
            }
            Segment::Columns(children) => {
                b.children = children;
                b.content_width = col_w;
                let single_h = layout_block_children(
                    b,
                    definite_height,
                    ctx,
                    abs_cb,
                    abs_pos,
                    &[],
                    definite_content_h,
                );
                let laid_out = core::mem::take(&mut b.children);
                // Decide the column height.
                let col_h = if b.styles.column_fill_auto {
                    definite_content_h.unwrap_or(single_h.max(1.0))
                } else if let Some(hc) = definite_content_h {
                    if single_h > n as f32 * hc + 0.5 {
                        hc
                    } else {
                        balance_column_height(
                            &laid_out, n, col_w, gap, content_x, content_y,
                            content_w, rtl, single_h, hc,
                        )
                    }
                } else {
                    balance_column_height(
                        &laid_out, n, col_w, gap, content_x, content_y,
                        content_w, rtl, single_h, single_h.max(1.0),
                    )
                };
                let mut columnizer = Columnizer {
                    col_h: col_h.max(1.0),
                    col_w,
                    gap,
                    content_x,
                    content_y,
                    seg_y,
                    total_w: content_w,
                    rtl,
                    col: 0,
                    col_top: 0.0,
                    max_bottom: 0.0,
                    pending_break: false,
                    max_col: 0,
                    in_float: false,
                };
                columnizer.place_siblings(
                    laid_out,
                    -content_x,
                    -content_y,
                    true,
                    &mut out,
                );
                let columns_used = columnizer.columns_used();
                let seg_h = if b.styles.column_fill_auto {
                    definite_content_h.unwrap_or(columnizer.max_bottom)
                } else {
                    col_h
                };
                // Column rules between used columns.
                let rule_style = b.styles.column_rule_style.clone();
                if !rule_style.is_empty()
                    && rule_style != "none"
                    && rule_style != "hidden"
                    && columns_used > 1
                {
                    let rule_w = b
                        .styles
                        .column_rule_width
                        .as_ref()
                        .and_then(|raw| {
                            eval(raw, content_w, b.styles.font_size, ctx)
                        })
                        .unwrap_or(3.0)
                        .max(0.0);
                    if rule_w > 0.0 && gap > 0.0 {
                        for c in 0..columns_used - 1 {
                            let mut rule = LayoutBox::new(
                                "#column-rule",
                                BoxType::Block,
                                b.styles.clone(),
                                "",
                            );
                            rule.dom_path = None;
                            rule.styles.background_color =
                                Some(b.styles.column_rule_color
                                    .or(b.styles.color)
                                    .unwrap_or(Color::black()));
                            rule.styles.background_layers = Vec::new();
                            rule.styles.border_width =
                                core::array::from_fn(|_| String::from("0"));
                            rule.styles.padding =
                                core::array::from_fn(|_| String::from("0"));
                            rule.styles.margin =
                                core::array::from_fn(|_| String::from("0"));
                            let left_col_x = if rtl {
                                columnizer.col_x(c + 1)
                            } else {
                                columnizer.col_x(c)
                            };
                            rule.x = left_col_x + col_w
                                + (gap - rule_w.min(gap)) / 2.0;
                            rule.y = seg_y;
                            rule.width = rule_w.min(gap);
                            rule.height = seg_h;
                            rule.content_width = rule.width;
                            rule.content_height = seg_h;
                            out.push(rule);
                        }
                    }
                }
                seg_y += seg_h;
                total_h += seg_h;
            }
        }
    }
    b.children = out;
    b.content_width = content_w;
    b.scroll_width = content_w;
    total_h
}

/// Smallest column height (<= cap) at which the segment fits
/// in `n` columns, by binary search over trial fragmentations.
#[allow(clippy::too_many_arguments)]
fn balance_column_height(
    laid_out: &[LayoutBox],
    n: usize,
    col_w: f32,
    gap: f32,
    content_x: f32,
    content_y: f32,
    content_w: f32,
    rtl: bool,
    single_h: f32,
    cap: f32,
) -> f32 {
    if single_h <= 0.0 {
        return 0.0;
    }
    let fits = |h: f32| -> bool {
        let trial: Vec<LayoutBox> =
            laid_out.iter().map(|c| c.clone_box_deep()).collect();
        let mut columnizer = Columnizer {
            col_h: h.max(1.0),
            col_w,
            gap,
            content_x,
            content_y,
            seg_y: content_y,
            total_w: content_w,
            rtl,
            col: 0,
            col_top: 0.0,
            max_bottom: 0.0,
            pending_break: false,
            max_col: 0,
            in_float: false,
        };
        let mut sink: Vec<LayoutBox> = Vec::new();
        columnizer.place_siblings(trial, -content_x, -content_y, true, &mut sink);
        columnizer.columns_used() <= n
    };
    let mut lo = (single_h / n as f32).max(1.0);
    let mut hi = cap.max(lo);
    if fits(lo) {
        // Still may shrink below total/n when unbreakable items
        // leave gaps; probe down a little for a tighter balance.
        let mut probe = lo;
        for _ in 0..8 {
            let cand = (probe * 0.9).max(1.0);
            if fits(cand) {
                probe = cand;
            } else {
                break;
            }
        }
        return probe;
    }
    if !fits(hi) {
        return hi;
    }
    for _ in 0..32 {
        if hi - lo < 0.02 {
            break;
        }
        let mid = (lo + hi) / 2.0;
        if fits(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

/// CSS margin collapsing: largest positive plus most negative.
fn collapse_margins(a: f32, b: f32) -> f32 {
    a.max(b).max(0.0) + a.min(b).min(0.0)
}

fn establishes_bfc(b: &LayoutBox) -> bool {
    b.styles.flow_root
        || b.styles.is_multicol()
        || matches!(b.styles.overflow_y, Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
        || matches!(b.styles.overflow_x, Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
        || b.styles.float != Float::None
        || matches!(b.styles.position, Position::Absolute | Position::Fixed)
        || matches!(b.box_type, BoxType::InlineBlock | BoxType::Flex
            | BoxType::InlineFlex | BoxType::Grid | BoxType::InlineGrid
            | BoxType::Table | BoxType::InlineTable)
        || b.styles.table_caption
        // Table cells establish a BFC: child margins do not
        // collapse through the cell.
        || b.styles.table_cell
        || b.styles.table_cell_bfc
}

fn edge_is_zero(raw: &str, containing_width: f32, fs: f32, ctx: &Ctx) -> bool {
    eval(raw, containing_width, fs, ctx).map(|v| v == 0.0).unwrap_or(true)
}

/// A box whose top and bottom margins collapse with each other
/// and with adjoining margins: no in-flow content (floats and
/// abspos don't count), no height/padding/border/BFC/clearance.
fn is_self_collapsing(
    b: &LayoutBox,
    containing_width: f32,
    height_basis: Option<f32>,
    ctx: &Ctx,
) -> bool {
    // A percentage height against an indefinite containing
    // height computes to auto (and percentage min-height to
    // 0), so it does not separate the margins; resolving it
    // against the containing *width* would invent a height.
    let height_is_zero = |raw: &str| {
        if raw.contains('%') && height_basis.is_none() {
            true
        } else {
            eval(raw, height_basis.unwrap_or(0.0), b.styles.font_size, ctx)
                .unwrap_or(1.0) == 0.0
        }
    };
    let child_height_basis = definite_height_value(b, height_basis, ctx)
        .map(|h| (h - extras_estimate_h(b, ctx)).max(0.0));
    // Percentage padding/border of children resolves against
    // this box's content width when it is definite (e.g. a
    // width:0 container makes padding:100% resolve to 0).
    let inner_width = definite_width_value(b, Some(containing_width), ctx)
        .map(|w| (w - extras_estimate_w(b, ctx)).max(0.0))
        .unwrap_or(containing_width);
    b.text.is_none()
        && !is_replaced(b)
        && !b.is_inline_level()
        && !establishes_bfc(b)
        && (b.styles.clear.is_empty() || b.styles.clear == "none")
        && b.styles.height.as_ref()
            .map(|h| height_is_zero(h))
            .unwrap_or(true)
        && b.styles.min_height.as_ref()
            .map(|h| height_is_zero(h))
            .unwrap_or(true)
        && edge_is_zero(&b.styles.padding[0], containing_width, b.styles.font_size, ctx)
        && edge_is_zero(&b.styles.padding[2], containing_width, b.styles.font_size, ctx)
        && edge_is_zero(&b.styles.border_width[0], containing_width, b.styles.font_size, ctx)
        && edge_is_zero(&b.styles.border_width[2], containing_width, b.styles.font_size, ctx)
        && b.children.iter().all(|c| {
            c.box_type == BoxType::None
                || c.is_out_of_flow()
                || c.styles.float != Float::None
                || is_whitespace_text(c)
                || is_self_collapsing(c, inner_width, child_height_basis, ctx)
        })
}

/// Widest float margin-box width among descendants (for the
/// adjoining-float separation estimate in effective margins).
fn descendant_float_width(b: &LayoutBox, containing_width: f32, ctx: &Ctx) -> f32 {
    let mut w = 0.0f32;
    for c in &b.children {
        if c.styles.float != Float::None {
            let fw = definite_width_value(c, Some(containing_width), ctx)
                .unwrap_or_else(|| natural_width(c, ctx));
            w = w.max(fw);
        } else {
            w = w.max(descendant_float_width(c, containing_width, ctx));
        }
    }
    w
}

fn descendant_float_sides(b: &LayoutBox, out: &mut Vec<Float>) {
    for c in &b.children {
        if c.styles.float != Float::None {
            out.push(c.styles.float);
        } else {
            descendant_float_sides(c, out);
        }
    }
}

/// Does the leading in-flow content of `b` have clearance?
fn leading_clear(b: &LayoutBox) -> Option<String> {
    // Descend the first-in-flow-child chain looking for a
    // cleared box, noting floats inside the chain on the way:
    // clearance against one of those internal floats does not
    // inhibit top-margin collapsing through the chain, but
    // clearance against an outside float does.
    let mut internal_left = false;
    let mut internal_right = false;
    let mut b = b;
    loop {
        if !b.styles.clear.is_empty() && b.styles.clear != "none" {
            let clear = b.styles.clear.clone();
            let internal = (clear == "both" && (internal_left || internal_right))
                || (clear == "left" && internal_left)
                || (clear == "right" && internal_right);
            return if internal { None } else { Some(clear) };
        }
        if establishes_bfc(b) {
            return None;
        }
        // Border/padding separate this box's top margin from
        // its children's: clearance inside does not inhibit
        // collapsing through this box's top.
        if !raw_len_is_zero(&b.styles.padding[0])
            || !border_side_is_zero(&b.styles, 0)
        {
            return None;
        }
        let mut next: Option<&LayoutBox> = None;
        for c in &b.children {
            if c.box_type == BoxType::None || c.is_out_of_flow()
                || is_whitespace_text(c)
            {
                continue;
            }
            if c.styles.float != Float::None {
                match c.styles.float {
                    Float::Left => internal_left = true,
                    Float::Right => internal_right = true,
                    Float::None => {}
                }
                continue;
            }
            if c.is_inline_level() {
                return None;
            }
            next = Some(c);
            break;
        }
        match next {
            Some(c) => b = c,
            None => return None,
        }
    }
}

/// Specified width of the leading BFC box in `b`, if any.
fn leading_bfc_width(b: &LayoutBox, containing_width: f32, ctx: &Ctx) -> Option<f32> {
    if establishes_bfc(b) {
        return definite_width_value(b, Some(containing_width), ctx);
    }
    for c in &b.children {
        if c.box_type == BoxType::None || c.is_out_of_flow()
            || c.styles.float != Float::None || is_whitespace_text(c)
        {
            continue;
        }
        if c.is_inline_level() {
            return None;
        }
        return leading_bfc_width(c, containing_width, ctx);
    }
    None
}

/// Effective top margin after parent/first-child collapsing.
/// Margins collapse through leading self-collapsing boxes
/// (including float-only boxes: an adjoining float is pulled
/// by the collapsed margin), up to the first in-flow content.
/// Exception: a BFC box that cannot fit beside an adjoining
/// float separates its margin from the float, so its margin
/// does not collapse through.
fn effective_margin_top(child: &LayoutBox, containing_width: f32, height_basis: Option<f32>, ctx: &Ctx) -> f32 {
    let own = child_margin_top_estimate(child, containing_width, ctx);
    if establishes_bfc(child)
        || !edge_is_zero(&child.styles.padding[0], containing_width,
            child.styles.font_size, ctx)
        || !edge_is_zero(&child.styles.border_width[0], containing_width,
            child.styles.font_size, ctx)
    {
        return own;
    }
    // Children resolve against this box's content width when
    // it is definite (fit-beside-float is judged there).
    let inner_w = definite_width_value(child, Some(containing_width), ctx)
        .map(|w| (w - extras_estimate_w(child, ctx)).max(0.0))
        .unwrap_or(containing_width);
    let child_basis = definite_height_value(child, height_basis, ctx)
        .map(|h| (h - extras_estimate_h(child, ctx)).max(0.0));
    let mut result = own;
    let mut empty_margin_nonzero = false;
    let mut adjoining_float_w = 0.0f32;
    let mut adjoining_float_sides: Vec<Float> = Vec::new();
    for c in &child.children {
        if c.box_type == BoxType::None || c.is_out_of_flow() {
            continue;
        }
        if c.styles.float != Float::None {
            adjoining_float_sides.push(c.styles.float);
            adjoining_float_w = adjoining_float_w.max(
                definite_width_value(c, Some(inner_w), ctx)
                    .unwrap_or_else(|| natural_width(c, ctx)));
            continue;
        }
        if c.is_inline_level() {
            if is_whitespace_text(c) {
                continue;
            }
            return result;
        }
        if is_self_collapsing(c, inner_w, None, ctx) {
            if effective_margin_top(c, inner_w, child_basis, ctx).abs() > 0.01
                || effective_margin_bottom(c, inner_w, child_basis, ctx).abs() > 0.01
            {
                empty_margin_nonzero = true;
            }
            let dfw = descendant_float_width(c, inner_w, ctx);
            if dfw > 0.0 {
                descendant_float_sides(c, &mut adjoining_float_sides);
            }
            adjoining_float_w = adjoining_float_w.max(dfw);
            result = collapse_margins(result, collapse_margins(
                effective_margin_top(c, inner_w, child_basis, ctx),
                effective_margin_bottom(c, inner_w, child_basis, ctx),
            ));
            continue;
        }
        if leading_clear(c).is_some()
            && (own.abs() > 0.01 || empty_margin_nonzero)
        {
            // Clearance inhibits collapsing with the parent's
            // own top margin and with adjoining empty-box
            // margins in the same collapse group: only the
            // margins accumulated before the cleared box
            // collapse through.
            return result;
        }
        if adjoining_float_w > 0.0 {
            // Clearance / BFC separation: the margin does not
            // collapse through past an adjoining float.
            if let Some(side) = leading_clear(c) {
                let matches = side == "both"
                    || (side == "left"
                        && adjoining_float_sides.contains(&Float::Left))
                    || (side == "right"
                        && adjoining_float_sides.contains(&Float::Right));
                if matches {
                    return result;
                }
            }
            if let Some(w) = leading_bfc_width(c, inner_w, ctx) {
                if adjoining_float_w + w > inner_w + 0.5 {
                    return result;
                }
            }
        }
        return collapse_margins(result,
            effective_margin_top(c, inner_w, child_basis, ctx));
    }
    result
}

fn effective_margin_bottom(child: &LayoutBox, containing_width: f32, height_basis: Option<f32>, ctx: &Ctx) -> f32 {
    let own = if child.styles.margin[2].trim().eq_ignore_ascii_case("auto") {
        0.0
    } else {
        eval(&child.styles.margin[2], containing_width,
            child.styles.font_size, ctx).unwrap_or(0.0)
    };
    // A definite non-zero height separates the bottom margin;
    // a zero height does not (margins collapse through it),
    // and a percentage height against an indefinite containing
    // height computes to auto and does not either.
    let definite_h = definite_height_value(child, height_basis, ctx);
    let height_separates = definite_h.map(|v| v != 0.0).unwrap_or(false)
        || child.styles.height.as_ref()
            .map(|h| sizing_keyword(h).is_some())
            .unwrap_or(false);
    if establishes_bfc(child) || height_separates
        || !edge_is_zero(&child.styles.padding[2], containing_width,
            child.styles.font_size, ctx)
        || !edge_is_zero(&child.styles.border_width[2], containing_width,
            child.styles.font_size, ctx)
    {
        return own;
    }
    // A min/max-height that actually constrains the height
    // separates the last child's bottom margin from the
    // parent's (it stays inside / overflows the parent).
    {
        let content_est: f32 = child.children.iter()
            .filter(|c| c.box_type != BoxType::None
                && !c.is_out_of_flow()
                && c.styles.float == Float::None
                && !is_whitespace_text(c))
            .map(|c| definite_height_value(c, None, ctx)
                .unwrap_or_else(|| natural_height(c, containing_width, ctx)))
            .sum();
        let min_h = child.styles.min_height.as_ref()
            .and_then(|raw| {
                if raw.contains('%') && height_basis.is_none() {
                    None
                } else {
                    eval(raw, height_basis.unwrap_or(0.0),
                        child.styles.font_size, ctx)
                }
            });
        let max_h = child.styles.max_height.as_ref()
            .and_then(|raw| {
                if raw.contains('%') && height_basis.is_none() {
                    None
                } else {
                    eval(raw, height_basis.unwrap_or(0.0),
                        child.styles.font_size, ctx)
                }
            });
        if min_h.map(|v| v > content_est + 0.5).unwrap_or(false)
            || max_h.map(|v| v < content_est - 0.5).unwrap_or(false)
        {
            return own;
        }
    }
    let child_basis = definite_h
        .map(|h| (h - extras_estimate_h(child, ctx)).max(0.0));
    let inner_w = definite_width_value(child, Some(containing_width), ctx)
        .map(|w| (w - extras_estimate_w(child, ctx)).max(0.0))
        .unwrap_or(containing_width);
    let mut result = own;
    for c in child.children.iter().rev() {
        if c.box_type == BoxType::None || c.is_out_of_flow()
            || c.styles.float != Float::None
        {
            continue;
        }
        if c.is_inline_level() {
            if is_whitespace_text(c) {
                continue;
            }
            return result;
        }
        if is_self_collapsing(c, inner_w, child_basis, ctx) {
            result = collapse_margins(result, collapse_margins(
                effective_margin_top(c, inner_w, child_basis, ctx),
                effective_margin_bottom(c, inner_w, child_basis, ctx),
            ));
            continue;
        }
        return collapse_margins(result,
            effective_margin_bottom(c, inner_w, child_basis, ctx));
    }
    result
}

fn child_margin_top_estimate(child: &LayoutBox, containing_width: f32, ctx: &Ctx) -> f32 {
    if child.styles.margin[0].trim().eq_ignore_ascii_case("auto") {
        0.0
    } else {
        eval(&child.styles.margin[0], containing_width, child.styles.font_size, ctx).unwrap_or(0.0)
    }
}

/// Split text children into word atoms (normal wrapping), line
/// atoms (pre), or leave whole (nowrap). Idempotent: word atoms
/// contain no spaces; pre lines contain no '\n'.
fn split_text_children(b: &mut LayoutBox) {
    let mut out: Vec<LayoutBox> = Vec::with_capacity(b.children.len());
    for child in b.children.drain(..) {
        if child.text.is_none() || child.tag == "textarea" {
            out.push(child);
            continue;
        }
        let text = child.text.clone().unwrap();
        match child.styles.white_space {
            WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::PreLine => {
                let lines: Vec<&str> = text.split('\n').collect();
                for (li, line) in lines.iter().enumerate() {
                    if li > 0 {
                        out.push(br_box(&child));
                    }
                    if !line.is_empty() {
                        let mut atom = clone_text_box(&child, line);
                        if child.styles.white_space == WhiteSpace::PreLine {
                            atom.text = Some(collapse_ws(line));
                        }
                        out.push(atom);
                    }
                }
            }
            // Nowrap text splits into word/space atoms like
            // normal text; the atoms carry white-space:nowrap,
            // so line breaking still cannot break between them,
            // but edge spaces trim at line/run boundaries (a
            // float between nowrap runs must not double-count
            // the adjoining collapsed space).
            WhiteSpace::Normal | WhiteSpace::Nowrap => {
                if child.styles.break_word
                    && child.styles.white_space == WhiteSpace::Normal
                {
                    // break-all / anywhere: one atom per
                    // character so lines can break anywhere.
                    let mut pending_space = false;
                    for ch in text.chars() {
                        if is_css_space(ch) {
                            pending_space = true;
                        } else {
                            if pending_space {
                                out.push(clone_text_box(&child, " "));
                                pending_space = false;
                            }
                            out.push(clone_text_box(
                                &child,
                                &alloc::string::String::from(ch),
                            ));
                        }
                    }
                    if pending_space {
                        out.push(clone_text_box(&child, " "));
                    }
                    continue;
                }
                // Words and single-space separators. Edge spaces
                // matter when the text node sits next to an inline
                // element ("Score: <span>0</span> | Reach"): emit
                // them as space atoms; line layout trims them at
                // line edges.
                if text.starts_with(is_css_space)
                    && text.chars().any(|c| !is_css_space(c))
                {
                    out.push(clone_text_box(&child, " "));
                }
                let mut word = String::new();
                let mut pending_space = false;
                let mut first = true;
                for ch in text.chars() {
                    if is_css_space(ch) {
                        if !word.is_empty() {
                            if pending_space && !first {
                                out.push(clone_text_box(&child, " "));
                            }
                            out.push(clone_text_box(&child, &word));
                            word.clear();
                            first = false;
                        }
                        pending_space = true;
                    } else {
                        word.push(ch);
                        // Break opportunity after a hyphen:
                        // emit the segment as its own atom so
                        // line breaking can wrap there, as
                        // min-content sizing already assumes.
                        if ch == '-'
                            && word.len() > 1
                            && word[..word.len() - 1]
                                .chars()
                                .last()
                                .map(|c| c.is_alphanumeric())
                                .unwrap_or(false)
                        {
                            if pending_space && !first {
                                out.push(clone_text_box(&child, " "));
                            }
                            out.push(clone_text_box(&child, &word));
                            word.clear();
                            first = false;
                            pending_space = false;
                        }
                    }
                }
                if !word.is_empty() {
                    if pending_space && !first {
                        out.push(clone_text_box(&child, " "));
                    }
                    out.push(clone_text_box(&child, &word));
                } else if pending_space && !first {
                    // Trailing space before an inline sibling.
                    out.push(clone_text_box(&child, " "));
                } else if pending_space && first {
                    // Whitespace-only: a single space atom (trimmed
                    // at line edges; gives spacing between inlines).
                    out.push(clone_text_box(&child, " "));
                }
            }
        }
    }
    // Whitespace collapsing spans text-node boundaries: a
    // comment (or empty inline) between two text nodes must
    // not turn ", " + "\n  " into two spaces. Collapse runs
    // of space atoms to one.
    let mut deduped: Vec<LayoutBox> = Vec::with_capacity(out.len());
    for atom in out {
        let is_space = atom.text.as_deref() == Some(" ")
            && matches!(atom.styles.white_space,
                WhiteSpace::Normal | WhiteSpace::Nowrap);
        if is_space
            && deduped.last().map(|a: &LayoutBox| {
                a.text.as_deref() == Some(" ")
                    && matches!(a.styles.white_space,
                        WhiteSpace::Normal | WhiteSpace::Nowrap)
            }).unwrap_or(false)
        {
            continue;
        }
        deduped.push(atom);
    }
    b.children = deduped;
}

fn collapse_ws_preserve_edges(text: &str) -> String {
    let mut out = String::new();
    let mut last_space = false;
    for ch in text.chars() {
        if is_css_space(ch) {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out
}

/// Text atoms carry font/colour/decoration from their parent
/// element, but NOT its box model (width/padding/background/…):
/// copying those made every word as wide as its container.
fn sanitize_text_styles(styles: &mut LayoutStyles) {
    styles.display = BoxType::Inline;
    styles.position = Position::Static;
    styles.top = None;
    styles.right = None;
    styles.bottom = None;
    styles.left = None;
    styles.width = None;
    styles.height = None;
    styles.min_width = None;
    styles.max_width = None;
    styles.min_height = None;
    styles.max_height = None;
    styles.margin = core::array::from_fn(|_| String::from("0"));
    styles.padding = core::array::from_fn(|_| String::from("0"));
    styles.border_width = core::array::from_fn(|_| String::from("0"));
    styles.border_color = [None; 4];
    styles.background_color = None;
    styles.background_layers = Vec::new();
    styles.opacity = 1.0;
    styles.z_auto = true;
    styles.z_index = 0;
    styles.overflow_x = Overflow::Visible;
    styles.overflow_y = Overflow::Visible;
    styles.float = Float::None;
    styles.transform = Transform::identity();
    styles.box_shadow = None;
    styles.flex_grow = 0.0;
    styles.flex_basis = None;
    styles.aspect_ratio = None;
    styles.flow_root = false;
    styles.display_contents = false;
    styles.column_count = None;
    styles.column_width = None;
    styles.column_span_all = false;
    styles.content = None;
    styles.counter_reset = None;
    styles.counter_increment = None;
    styles.counter_set = None;
    styles.list_item = false;
    styles.clear = String::new();
    // Text boxes clone the parent element's styles; table
    // internal flags must not leak onto them, or table fixup
    // wraps caption/cell text in an anonymous table.
    styles.table_cell = false;
    styles.table_row = false;
    styles.table_caption = false;
}

fn clone_text_box(src: &LayoutBox, text: &str) -> LayoutBox {
    let mut styles = src.styles.clone();
    sanitize_text_styles(&mut styles);
    let mut atom = LayoutBox::new(&src.tag, BoxType::Inline, styles, "");
    atom.dom_path = src.dom_path.clone();
    atom.is_link = src.is_link;
    atom.text_va_own = src.text_va_own;
    atom.text = Some(String::from(text));
    atom
}

fn br_box(src: &LayoutBox) -> LayoutBox {
    let mut styles = src.styles.clone();
    sanitize_text_styles(&mut styles);
    let mut atom = LayoutBox::new("br", BoxType::Inline, styles, "");
    atom.dom_path = src.dom_path.clone();
    atom
}

/// Lay out an inline run b.children[start..end]; returns height.
#[allow(clippy::too_many_arguments)]
/// Distance from an inline atom's border-box top to its
/// baseline (synthesized at the bottom margin edge when the
/// atom has no text baseline).
fn atom_baseline_offset(child: &LayoutBox, ctx: &Ctx) -> f32 {
    if child.text.is_some() {
        return child.styles.font_size * font_ascent_factor(&child.styles);
    }
    if child.inline_decorated {
        if child.height <= child.border.vertical()
            + child.padding.vertical() + 0.5
            && (child.border.vertical() + child.padding.vertical() > 0.5
                || child.styles.position == Position::Static)
        {
            return child.height;
        }
        if child.children.is_empty() {
            // Empty fragment: baseline as if it held text at
            // its line-height, so the border box top sits at
            // the line top plus half-leading.
            let font = child.styles.font_size;
            let lh = child.styles.line_height(ctx);
            return child.border.top + child.padding.top
                + (lh - font * font_normal_lh_factor(&child.styles)) / 2.0
                + font * font_ascent_factor(&child.styles);
        }
        // An empty inline box (e.g. a relpos span holding only
        // an abspos child) still has a font-content baseline:
        // its padding box top sits at the line top, which is
        // the containing block for the abspos child.
        return child.border.top + child.padding.top
            + child.styles.font_size * font_ascent_factor(&child.styles);
    }
    // An inline-block's baseline is its last line box's
    // baseline, synthesized at the bottom margin edge when
    // it has no in-flow line boxes or overflow is not
    // visible. Inline-flex/grid/table use their first
    // baseline (flex_baseline / first row).
    if child.box_type == BoxType::InlineBlock {
        if child.styles.overflow_x != Overflow::Visible
            || child.styles.overflow_y != Overflow::Visible
        {
            return child.height + child.margin.bottom;
        }
        // The baseline may overflow the box (negative
        // half-leading), so do not clamp it to the height.
        return last_baseline(child, ctx)
            .unwrap_or(child.height + child.margin.bottom);
    }
    first_baseline(child, ctx)
        .unwrap_or(child.height + child.margin.bottom)
}

/// Ascent/descent of an atom around the line baseline,
/// including half-leading for text and decorated inline boxes.
/// A decorated inline box holding only text: its line-box
/// contribution is its line-height, not its content-area
/// (font-size) height — with negative leading the background
/// overflows the line box instead of growing it.
fn decorated_text_only(child: &LayoutBox) -> bool {
    // Out-of-flow children are not in-flow atomic content:
    // a decorated inline holding text plus an abspos box
    // still contributes its line-height to the line box,
    // not its content-area height (abspos-negative-margin-
    // 001: counting the abspos made the line 12px instead
    // of the 10px line-height and shifted the blue box).
    child.inline_decorated
        // Multi-line atomic decorated inline (see height in
        // calculate_layout): its line-box contribution is
        // its full height, not one line-height.
        && child.height
            <= child.border.vertical() + child.padding.vertical()
                + child.styles.font_size * 1.5
        && child.children.iter().all(|c| {
            c.text.is_some()
                || c.tag == "br"
                || c.box_type == BoxType::None
                || c.is_out_of_flow()
        })
        && child.children.iter().any(|c| {
            c.text.as_deref().map(|t| !t.trim().is_empty()).unwrap_or(false)
        })
}

fn atom_ascent_descent(child: &LayoutBox, ctx: &Ctx) -> (f32, f32) {
    let font = child.styles.font_size;
    let lh = child.styles.line_height(ctx);
    let half_leading = (lh - font * font_normal_lh_factor(&child.styles)) / 2.0;
    if child.text.is_some() {
        let ascent = half_leading + font * font_ascent_factor(&child.styles);
        (ascent, lh - ascent)
    } else if child.inline_decorated {
        if child.height <= child.border.vertical()
            + child.padding.vertical() + 0.5
            && (child.border.vertical() + child.padding.vertical() > 0.5
                || child.styles.position == Position::Static)
        {
            // Empty fragment: line box is its border box.
            (child.height, 0.0)
        } else if decorated_text_only(child) || child.children.is_empty() {
            // Decorated text-only / empty fragment contributes
            // its line-height, like the strut of its font.
            let ascent = half_leading + font * font_ascent_factor(&child.styles);
            (ascent, lh - ascent)
        } else {
            // Taller atomic content reaches further from the
            // baseline. Padding/border of the inline box do
            // not grow the line box.
            let offset = atom_baseline_offset(child, ctx);
            let content_ascent =
                offset - child.border.top - child.padding.top;
            let content_descent = child.height
                - child.border.bottom
                - child.padding.bottom
                - offset;
            let ascent = (half_leading + font * font_ascent_factor(&child.styles))
                .max(content_ascent);
            let descent = (lh - half_leading - font * font_ascent_factor(&child.styles))
                .max(content_descent);
            (ascent, descent)
        }
    } else {
        let base = atom_baseline_offset(child, ctx);
        // Synthesized baseline at the bottom margin edge makes
        // this negative; the caller's margin-bottom cancels it.
        (base, child.height - base)
    }
}

/// Downward shift from baseline alignment for sub/super and
/// vertical-align: <length>|<percentage> (percentage of the
/// box's line-height; positive length raises the box).
fn va_baseline_shift(child: &LayoutBox, ctx: &Ctx) -> f32 {
    match child.styles.vertical_align {
        VerticalAlign::Sub => child.styles.font_size * 0.15,
        VerticalAlign::Super => -child.styles.font_size * 0.35,
        VerticalAlign::Baseline => child
            .styles
            .vertical_align_len
            .as_ref()
            .and_then(|raw| {
                eval(raw, child.styles.line_height(ctx), child.styles.font_size, ctx)
            })
            .map(|raise| -raise)
            .unwrap_or(0.0),
        _ => 0.0,
    }
}

/// Border-box top relative to the line baseline for
/// middle/text-top/text-bottom alignment. The parent content
/// area is 0.92em above and 0.28em below the baseline in this
/// engine's font model; x-height is taken as 0.5em.
fn va_placement_rel_baseline(child: &LayoutBox, parent_fs: f32, ctx: &Ctx) -> f32 {
    let lh = child.styles.line_height(ctx);
    let half_leading =
        (lh - child.styles.font_size * font_normal_lh_factor(&child.styles)) / 2.0;
    let parent_ascent = parent_fs * font_ascent_factor(&child.styles);
    // For a text / decorated-text-only inline box, the box
    // being aligned is the inline box (line-height tall);
    // its border-box top sits half-leading above the
    // content-area top the renderer paints from. Aligning
    // the content top instead misplaces the box by the
    // half-leading whenever line-height differs from the
    // normal line-height (vertical-align-negative-leading-001,
    // vertical-align-middle-*).
    let inline_text = child.text.is_some() || decorated_text_only(child);
    let extras_top = child.border.top + child.padding.top;
    match child.styles.vertical_align {
        VerticalAlign::Middle => {
            if inline_text {
                -parent_fs * 0.25 - lh / 2.0 + half_leading
                    - extras_top
            } else {
                let child_h = child.height + child.margin.vertical();
                -parent_fs * 0.25 - child_h / 2.0 + child.margin.top
            }
        }
        VerticalAlign::TextTop => {
            if inline_text {
                -parent_ascent + half_leading - extras_top
            } else if child.inline_decorated {
                -parent_ascent
            } else {
                -parent_ascent + child.margin.top
            }
        }
        VerticalAlign::TextBottom => {
            if inline_text {
                parent_fs * 0.28 - lh + half_leading - extras_top
            } else if child.inline_decorated {
                parent_fs * 0.28 - child.height
            } else {
                parent_fs * 0.28 - child.height - child.margin.bottom
            }
        }
        _ => 0.0,
    }
}

// ---------------------------------------------------------------------
// Inline fragmentation
//
// A decorated inline box (background/border/padding/margin) used
// to be laid out as one atomic inline-block: it could not break
// across lines, its internal lines wrapped at the container width
// rather than the remaining line width, and negative inline
// margins made every internal line overflow. Instead, eligible
// decorated inline boxes are expanded into their leaf items
// (words, spaces, atomic inlines) for line breaking in the parent
// run; start extras (margin/border/padding) attach to the first
// leaf, end extras to the last, and each line's slice of the box
// is recorded as a fragment rect for painting. This is the CSS
// inline formatting model (box-decoration-break: slice).
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct InlineFragment {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Border sides to paint [top, right, bottom, left].
    pub sides: [bool; 4],
}

#[derive(Clone)]
struct OwnerInfo {
    path: Vec<usize>,
    font_size: f32,
    ascent_factor: f32,
    normal_lh_factor: f32,
    line_height: f32,
    shift: f32,
    margin_top: f32,
    margin_bottom: f32,
    border_top: f32,
    border_bottom: f32,
    padding_top: f32,
    padding_bottom: f32,
    // Extras carried by this leaf (non-zero only on the owner's
    // first/last leaf, on the physical side they belong to).
    left_margin: f32,
    left_bp: f32,
    right_bp: f32,
    right_margin: f32,
    rtl: bool,
}

impl OwnerInfo {
    fn left_extras(&self) -> f32 {
        self.left_margin + self.left_bp
    }
    fn right_extras(&self) -> f32 {
        self.right_bp + self.right_margin
    }
}

struct InlineItem {
    path: Vec<usize>,
    owners: Vec<OwnerInfo>,
    width: f32,
    height: f32,
    margin_left: f32,
    margin_right: f32,
    margin_top: f32,
    margin_bottom: f32,
    baseline_offset: f32,
    ascent: f32,
    descent: f32,
    shift: f32,
    va: VerticalAlign,
    is_space: bool,
    is_br: bool,
    is_atomic: bool,
    break_before: bool,
    /// white-space: nowrap/pre on this atom: no soft break
    /// inside a run of such atoms, even when the container
    /// itself wraps.
    no_wrap: bool,
    class_text: String,
    // Placement results (run coordinates).
    placed_x: f32,
    placed_y: f32,
    line: usize,
    line_baseline_abs: f32,
}

impl InlineItem {
    fn advance(&self) -> f32 {
        self.owners.iter().map(|o| o.left_extras() + o.right_extras()).sum::<f32>()
            + self.margin_left
            + self.width
            + self.margin_right
    }
    fn left_extras(&self) -> f32 {
        self.owners.iter().map(|o| o.left_extras()).sum()
    }
}

fn get_box<'a>(b: &'a LayoutBox, path: &[usize]) -> &'a LayoutBox {
    let mut cur = b;
    for &i in path {
        cur = &cur.children[i];
    }
    cur
}

fn get_box_mut<'a>(b: &'a mut LayoutBox, path: &[usize]) -> &'a mut LayoutBox {
    let mut cur = b;
    for &i in path {
        cur = &mut cur.children[i];
    }
    cur
}

fn va_is_baselineish(b: &LayoutBox) -> bool {
    matches!(
        b.styles.vertical_align,
        VerticalAlign::Baseline | VerticalAlign::Sub | VerticalAlign::Super
    )
}

/// Can this decorated inline box be fragmented into leaf items?
fn inline_expandable(b: &LayoutBox, container_rtl: bool) -> bool {
    if !b.inline_decorated
        || b.text.is_some()
        || b.children.is_empty()
        || b.control.is_some()
        || b.svg.is_some()
        || b.image.is_some()
        || b.list_marker.is_some()
        || !va_is_baselineish(b)
        || b.styles.direction_rtl != container_rtl
        // white-space:pre fragments only at forced breaks
        // (br/newline), which the leaf items already carry,
        // so a pre inline box expands like a normal one and
        // its start/end margin/border/padding land on the
        // first/last fragment only, not on every line.
        // (Nowrap/pre-wrap stay atomic: soft-break behaviour
        // inside the box would change.)
        || !matches!(b.styles.white_space, WhiteSpace::Normal | WhiteSpace::Pre)
        || !matches!(
            b.styles.position,
            Position::Static | Position::Relative | Position::Sticky
        )
        || !b.styles.transform.is_identity()
        || b.styles.opacity < 0.999
        || b.styles.box_shadow.is_some()
        || b.styles.border_radius.is_some()
        || b.styles.background_layers.iter().any(|l| l.has_image())
        || b.styles.overflow_x != Overflow::Visible
        || b.styles.overflow_y != Overflow::Visible
        || b.styles.width.is_some()
        || b.styles.height.is_some()
        || b.styles.min_width.is_some()
        || b.styles.max_width.is_some()
        || b.styles.min_height.is_some()
        || b.styles.max_height.is_some()
        || b.styles.float != Float::None
        || b.is_out_of_flow()
    {
        return false;
    }
    let mut has_content = false;
    for child in &b.children {
        if child.box_type == BoxType::None {
            continue;
        }
        if child.is_out_of_flow() || child.styles.float != Float::None {
            return false;
        }
        if child.text.is_some() {
            if !matches!(
                child.styles.white_space,
                WhiteSpace::Normal | WhiteSpace::Pre
            ) {
                return false;
            }
            if !is_whitespace_text(child) {
                has_content = true;
            }
        } else if child.tag == "br" {
            has_content = true;
        } else if child.inline_decorated {
            if !inline_expandable(child, container_rtl) {
                return false;
            }
            has_content = true;
        } else if child.is_inline_level()
            && va_is_baselineish(child)
            && !is_math_tag(&child.tag)
        {
            has_content = true;
        } else {
            return false;
        }
    }
    has_content
}

/// Collect leaf items from an expandable decorated inline box at
/// `path`, appending to `items`. Owner extras are assigned to the
/// first/last leaf afterwards by the caller.
#[allow(clippy::too_many_arguments)]
fn collect_owner_items(
    b: &mut LayoutBox,
    path: &[usize],
    chain: &mut Vec<OwnerInfo>,
    container_rtl: bool,
    content_w: f32,
    height_basis: Option<f32>,
    ctx: &Ctx,
    abs_cb: AbsCb,
    abs_pos: (f32, f32),
    items: &mut Vec<InlineItem>,
) {
    // Split the owner's text children into word/space atoms and
    // resolve its edges (it will not go through calculate_layout).
    {
        let owner = get_box_mut(b, path);
        split_text_children(owner);
        resolve_edges(owner, content_w, ctx);
        owner.inline_fragments.clear();
        // Relative offset, as calculate_layout would set it.
        let mut dx = 0.0f32;
        let mut dy = 0.0f32;
        if matches!(owner.styles.position, Position::Relative | Position::Sticky) {
            if let Some(l) = &owner.styles.left.clone() {
                dx = eval(l, content_w, owner.styles.font_size, ctx).unwrap_or(0.0);
            } else if let Some(r) = &owner.styles.right.clone() {
                dx = -eval(r, content_w, owner.styles.font_size, ctx).unwrap_or(0.0);
            }
            if let Some(t) = &owner.styles.top.clone() {
                dy = eval(t, height_basis.unwrap_or(0.0), owner.styles.font_size, ctx)
                    .unwrap_or(0.0);
            } else if let Some(bot) = &owner.styles.bottom.clone() {
                dy = -eval(bot, height_basis.unwrap_or(0.0), owner.styles.font_size, ctx)
                    .unwrap_or(0.0);
            }
        }
        owner.visual_dx = dx;
        owner.visual_dy = dy;
    }
    let info = {
        let owner = get_box(b, path);
        OwnerInfo {
            path: path.to_vec(),
            font_size: owner.styles.font_size,
            ascent_factor: font_ascent_factor(&owner.styles),
            normal_lh_factor: font_normal_lh_factor(&owner.styles),
            line_height: owner.styles.line_height(ctx),
            shift: va_baseline_shift(owner, ctx),
            margin_top: owner.margin.top,
            margin_bottom: owner.margin.bottom,
            border_top: owner.border.top,
            border_bottom: owner.border.bottom,
            padding_top: owner.padding.top,
            padding_bottom: owner.padding.bottom,
            left_margin: 0.0,
            left_bp: 0.0,
            right_bp: 0.0,
            right_margin: 0.0,
            rtl: owner.styles.direction_rtl,
        }
    };
    chain.push(info);
    let child_count = get_box(b, path).children.len();
    for ci in 0..child_count {
        let mut child_path = path.to_vec();
        child_path.push(ci);
        let (is_text, is_br, is_decorated, box_type) = {
            let child = get_box(b, &child_path);
            (
                child.text.is_some(),
                child.tag == "br",
                child.inline_decorated,
                child.box_type,
            )
        };
        if box_type == BoxType::None {
            continue;
        }
        if is_decorated && !is_text {
            collect_owner_items(
                b,
                &child_path,
                chain,
                container_rtl,
                content_w,
                height_basis,
                ctx,
                abs_cb,
                abs_pos,
                items,
            );
            continue;
        }
        // Leaf: text atom, br, or atomic inline-level box.
        let item = {
            let child = get_box_mut(b, &child_path);
            if is_br {
                child.width = 0.0;
                child.height = child.styles.line_height(ctx);
                child.content_width = 0.0;
                child.content_height = child.height;
            } else if is_text {
                let text = child.text.clone().unwrap_or_default();
                child.width = text_width(child, &text);
                child.height = child.styles.line_height(ctx);
                child.content_width = child.width;
                child.content_height = child.height;
                resolve_edges(child, content_w, ctx);
            } else {
                let dims = Dimensions::shrink(content_w, height_basis);
                calculate_layout(child, &dims, ctx, abs_cb, abs_pos, &[]);
            }
            let child = get_box(b, &child_path);
            let (ascent, descent) = if is_text {
                let font = child.styles.font_size;
                let lh = child.styles.line_height(ctx);
                let asc = (lh - font * font_normal_lh_factor(&child.styles)) / 2.0
                    + font * font_ascent_factor(&child.styles);
                (asc, lh - asc)
            } else if is_br {
                (0.0, 0.0)
            } else {
                atom_ascent_descent(child, ctx)
            };
            InlineItem {
                path: child_path.clone(),
                owners: chain.clone(),
                width: child.width,
                height: child.height,
                margin_left: child.margin.left,
                margin_right: child.margin.right,
                margin_top: child.margin.top,
                margin_bottom: child.margin.bottom,
                baseline_offset: atom_baseline_offset(child, ctx),
                ascent,
                descent,
                shift: va_baseline_shift(child, ctx)
                    + chain.iter().map(|o| o.shift).sum::<f32>(),
                va: VerticalAlign::Baseline,
                is_space: child.text.as_deref() == Some(" "),
                is_br,
                is_atomic: !is_text && !is_br,
                break_before: false,
                no_wrap: matches!(
                    child.styles.white_space,
                    WhiteSpace::Nowrap | WhiteSpace::Pre
                ),
                class_text: match &child.text {
                    Some(t) => t.clone(),
                    None => box_text(child),
                },
                placed_x: 0.0,
                placed_y: 0.0,
                line: 0,
                line_baseline_abs: 0.0,
            }
        };
        items.push(item);
    }
    chain.pop();
}

/// Assign start/end extras of the owner at `path` to its first
/// and last leaf items.
fn assign_owner_extras(b: &LayoutBox, path: &[usize], items: &mut [InlineItem]) {
    // Physical left extras ride on the first leaf, right extras
    // on the last: placement advances left-to-right in visual
    // order, so the left border/padding must precede the first
    // content and the right border/padding follow the last.
    // (For a split-inline fragment the unwanted side was already
    // stripped by split_block_in_inline, so this also gives the
    // correct RTL fragment geometry.)
    let owner = get_box(b, path);
    let (left_margin, left_bp) = (owner.margin.left, owner.border.left + owner.padding.left);
    let (right_bp, right_margin) = (owner.border.right + owner.padding.right, owner.margin.right);
    let indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| it.owners.iter().any(|o| o.path == path))
        .map(|(i, _)| i)
        .collect();
    if indices.is_empty() {
        return;
    }
    let first = indices[0];
    let last = indices[indices.len() - 1];
    if let Some(info) = items[first].owners.iter_mut().find(|o| o.path == path) {
        info.left_margin = left_margin;
        info.left_bp = left_bp;
    }
    if let Some(info) = items[last].owners.iter_mut().find(|o| o.path == path) {
        info.right_bp = right_bp;
        info.right_margin = right_margin;
    }
}

/// An inline box with no in-flow content and no margin,
/// padding or border (e.g. the fragment left around an
/// abspos box when an inline is split by block children):
/// a line box containing only such boxes is zero-height
/// (CSS2 9.4.2), it does not get the strut height.
fn empty_inline_atom(b: &LayoutBox) -> bool {
    if b.box_type != BoxType::Inline
        || b.text.is_some()
        || b.inline_decorated
        || b.margin.horizontal() != 0.0
        || b.margin.vertical() != 0.0
        || b.padding.horizontal() != 0.0
        || b.padding.vertical() != 0.0
        || b.border.horizontal() != 0.0
        || b.border.vertical() != 0.0
    {
        return false;
    }
    b.children.iter().all(|c| {
        c.box_type == BoxType::None
            || c.is_out_of_flow()
            || is_whitespace_text(c)
            || empty_inline_atom(c)
    })
}

#[allow(clippy::too_many_arguments)]
fn layout_inline_run(
    b: &mut LayoutBox,
    start: usize,
    end: usize,
    content_x: f32,
    top: f32,
    content_w: f32,
    height_basis: Option<f32>,
    ctx: &Ctx,
    abs_cb: AbsCb,
    abs_pos: (f32, f32),
    floats: &[FloatBox],
    first_offset: f32,
    first_h: f32,
    first_line_indent: f32,
) -> (f32, f32, f32, f32) {
    let container_rtl = b.styles.direction_rtl;
    // Build the item list: plain atoms laid out shrink-to-fit,
    // eligible decorated inline boxes expanded into leaves.
    let mut items: Vec<InlineItem> = Vec::new();
    let mut owner_paths: Vec<Vec<usize>> = Vec::new();
    let lone_cleared_br = end - start == 1
        && b.children[start].tag == "br"
        && !b.children[start].styles.clear.is_empty()
        && b.children[start].styles.clear != "none";
    for i in start..end {
        let expand = inline_expandable(&b.children[i], container_rtl);
        if expand {
            let before = items.len();
            let mut chain: Vec<OwnerInfo> = Vec::new();
            collect_owner_items(
                b,
                &[i],
                &mut chain,
                container_rtl,
                content_w,
                height_basis,
                ctx,
                abs_cb,
                (abs_pos.0 + content_x, abs_pos.1 + top),
                &mut items,
            );
            for item in &items[before..] {
                for owner in &item.owners {
                    if !owner_paths.contains(&owner.path) {
                        owner_paths.push(owner.path.clone());
                    }
                }
            }
            continue;
        }
        let child = &mut b.children[i];
        if child.tag == "br" {
            child.width = 0.0;
            child.height = if lone_cleared_br {
                0.0
            } else {
                child.styles.line_height(ctx)
            };
            child.content_width = 0.0;
            child.content_height = child.height;
        } else {
            let dims = Dimensions::shrink(content_w, height_basis);
            child.x = content_x;
            child.y = top;
            calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + top), &[]);
        }
        let child = &b.children[i];
        let (ascent, descent) = atom_ascent_descent(child, ctx);
        items.push(InlineItem {
            path: vec![i],
            owners: Vec::new(),
            width: child.width,
            // Line-box contribution height (see
            // decorated_text_only); painting uses child.height.
            height: if decorated_text_only(child) {
                child.styles.line_height(ctx)
            } else {
                child.height
            },
            margin_left: child.margin.left,
            margin_right: child.margin.right,
            margin_top: child.margin.top,
            margin_bottom: child.margin.bottom,
            baseline_offset: atom_baseline_offset(child, ctx),
            ascent,
            descent,
            shift: va_baseline_shift(child, ctx),
            va: child.styles.vertical_align,
            is_space: child.text.as_deref() == Some(" "),
            is_br: child.tag == "br",
            is_atomic: child.text.is_none() && child.tag != "br",
            break_before: false,
            no_wrap: matches!(
                child.styles.white_space,
                WhiteSpace::Nowrap | WhiteSpace::Pre
            ),
            class_text: match &child.text {
                Some(t) => t.clone(),
                None => box_text(child),
            },
            placed_x: 0.0,
            placed_y: 0.0,
            line: 0,
            line_baseline_abs: 0.0,
        });
    }
    for path in &owner_paths {
        assign_owner_extras(b, path, &mut items);
    }
    // Break opportunities: after a space or forced break, or
    // beside an atomic inline. Adjacent word items with no
    // intervening space do not break (one word split by inline
    // boundaries).
    for idx in 1..items.len() {
        let prev_space = items[idx - 1].is_space;
        let prev_br = items[idx - 1].is_br;
        let prev_atomic = items[idx - 1].is_atomic;
        items[idx].break_before = prev_space
            || prev_br
            || prev_atomic
            || items[idx].is_atomic
            || items[idx - 1].class_text.ends_with('-')
            || get_box(b, &items[idx].path).styles.break_word;
    }

    let align = b.styles.text_align;
    let nowrap = matches!(b.styles.white_space, WhiteSpace::Nowrap | WhiteSpace::Pre);
    // Build lines: (item indices, width, height, top, first-line
    // continuation offset, br-ended). A line whose first atom
    // cannot fit beside a float shifts below the float, so tops
    // are not purely cumulative.
    let mut lines: Vec<(Vec<usize>, f32, f32, f32, f32, bool)> = Vec::new();
    let mut line: Vec<usize> = Vec::new();
    let mut line_w = first_offset;
    let mut line_h = first_h;
    let mut first_offset = first_offset;
    let mut y = top;
    let avail = |y: f32, floats: &[FloatBox]| -> (f32, f32) {
        let mut left = 0.0f32;
        let mut right = 0.0f32;
        for f in floats {
            if y >= f.y_start && y < f.y_end {
                match f.side {
                    Float::Left => left = left.max(f.x + f.width),
                    Float::Right => {
                        right = right.max(content_w - f.x)
                    }
                    Float::None => {}
                }
            }
        }
        (left, (content_w - left - right).max(0.0))
    };
    let mut idx = 0usize;
    while idx < items.len() {
        if items[idx].is_br {
            items[idx].placed_x = content_x + line_w;
            items[idx].placed_y = y;
            items[idx].line = lines.len();
            let h = line_h.max(items[idx].height)
                .max(b.styles.line_height(ctx));
            lines.push((core::mem::take(&mut line), line_w, h, y, first_offset, true));
            line_w = 0.0;
            line_h = 0.0;
            first_offset = 0.0;
            y += h;
            idx += 1;
            continue;
        }
        let is_space = items[idx].is_space;
        let advance = items[idx].advance();
        // Advance of the whole unbreakable segment starting
        // here: a negative end margin on an inline box ending
        // inside the segment can pull the segment's total back
        // inside the line even when its first atom projects
        // past the edge (the ends may project, the line fits).
        let segment_advance = {
            let mut total = advance;
            let mut j = idx + 1;
            while j < items.len()
                && !items[j].is_br
                && (!items[j].break_before
                    // In a nowrap container the whole run is
                    // one segment (float-nowrap-1). A nowrap
                    // span in a normal container is not: a
                    // float inside it splits the segment in
                    // this engine, and the unsplit reference
                    // must break the same way
                    // (float-nowrap-9 vs float-nowrap-3-ref).
                    || (nowrap
                        && items[j].no_wrap
                        && items[j - 1].no_wrap))
            {
                total += items[j].advance();
                j += 1;
            }
            // A collapsible space at the segment's end is
            // trimmed if the segment ends the line: its width
            // does not count against fitting (owner extras on
            // it still do).
            let mut k = j;
            while k > idx + 1 && items[k - 1].is_space {
                total -= items[k - 1].width;
                k -= 1;
            }
            total
        };
        let (_, mut avail_w) = avail(y, floats);
        if lines.is_empty() {
            avail_w = (avail_w - first_line_indent).max(10.0);
        }
        if !nowrap
            && !items[idx].no_wrap
            && line.is_empty()
            && first_offset > 0.0
            && !is_space
            && line_w + segment_advance > avail_w + 0.5
        {
            // Continuation does not fit on the previous line.
            // A nowrap continuation stays on the line and
            // overflows instead (floats in nowrap context).
            y += line_h;
            line_w = 0.0;
            line_h = 0.0;
            first_offset = 0.0;
            continue;
        }
        // No soft break between two nowrap atoms (the space
        // between them is itself nowrap); a break before the
        // first atom of a nowrap run is still allowed.
        let soft_break = items[idx].break_before
            && !(items[idx].no_wrap && idx > 0 && items[idx - 1].no_wrap);
        if !nowrap
            && !line.is_empty()
            && !is_space
            && soft_break
            && line_w + segment_advance > avail_w + 0.5
        {
            // Wrap before this atom.
            lines.push((core::mem::take(&mut line), line_w, line_h, y, first_offset, false));
            y += line_h;
            line_w = 0.0;
            line_h = 0.0;
            first_offset = 0.0;
            continue; // retry atom on the new line
        }
        if line.is_empty() && !is_space
            && segment_advance
                > avail_w
                    + if lines.is_empty() {
                        first_line_indent
                    } else {
                        0.0
                    }
                    + 0.5
            && avail_w < content_w - 0.5
            && first_offset == 0.0
            // Shifting below the float only helps when the
            // segment fits the full width, except on the
            // first line where a float preceding the text
            // pushes even an overflowing nowrap line below
            // it (float-nowrap-1 notref vs float-nowrap-3
            // reference, where the float follows the text
            // and the overflowing second line stays beside
            // it), and for a normal unbreakable word too
            // wide for the shortened line on any line
            // (float-no-content-beside-001 reference: the
            // word after <br> shifts below the float).
            && (lines.is_empty()
                || segment_advance <= content_w + 0.5
                || !items[idx].no_wrap)
        {
            // First unbreakable segment cannot fit in the
            // line box shortened by a float: shift the line
            // below the shallowest overlapping float. This
            // includes a nowrap segment wider than the
            // shortened line (float-nowrap-1 notref: float
            // before the text pushes the line below it; a
            // float after the text does not, because the
            // preceding run is not re-laid out in a nowrap
            // container). A continuation line (first_offset
            // > 0) is not shifted: its content follows the
            // float in the same line box.
            let mut next_y: Option<f32> = None;
            for f in floats {
                if y >= f.y_start && y < f.y_end {
                    next_y = Some(next_y.map(|n: f32| n.min(f.y_end))
                        .unwrap_or(f.y_end));
                }
            }
            if let Some(ny) = next_y {
                if ny > y {
                    y = ny;
                    continue;
                }
            }
        }
        if line.is_empty() && is_space {
            // Trim leading space; its owner start extras move to
            // the next item of the same owner on this line.
            let trimmed = items[idx].owners.clone();
            if idx + 1 < items.len() {
                for owner in &trimmed {
                    if owner.left_extras() != 0.0 {
                        if let Some(next) = items[idx + 1]
                            .owners
                            .iter_mut()
                            .find(|o| o.path == owner.path)
                        {
                            next.left_margin += owner.left_margin;
                            next.left_bp += owner.left_bp;
                        }
                    }
                }
            }
            items[idx].width = 0.0;
            idx += 1;
            continue;
        }
        items[idx].line = lines.len();
        line_w += advance;
        line_h = line_h.max(items[idx].height + items[idx].margin_top + items[idx].margin_bottom);
        line.push(idx);
        idx += 1;
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push((line, line_w, line_h, y, first_offset, false));
    }
    // Place lines.
    let mut cursor_y = top;
    let mut total_h = 0.0f32;
    let mut last_line_top = top;
    let mut last_line_w = 0.0f32;
    let mut last_line_h = 0.0f32;
    let line_count = lines.len();
    for (li, (atoms, width, _line_h, line_top, line_offset, br_ended)) in lines.into_iter().enumerate() {
        cursor_y = cursor_y.max(line_top);
        // Collapsible spaces at the line edges are removed, not
        // just discounted from the width: bidi reordering would
        // otherwise move a logical-trailing space to the visual
        // start of an RTL line and shift the content. Owner end
        // extras on a trimmed trailing space move to the
        // previous item of the same owner.
        let mut atoms = atoms;
        let mut width = width;
        while atoms.first().map(|&a| items[a].is_space).unwrap_or(false) {
            let a = atoms.remove(0);
            width -= items[a].advance();
            items[a].width = 0.0;
        }
        while atoms.last().map(|&a| items[a].is_space).unwrap_or(false) {
            let a = atoms.pop().unwrap();
            width -= items[a].advance();
            let trimmed = items[a].owners.clone();
            if let Some(&prev) = atoms.last() {
                for owner in &trimmed {
                    if owner.right_extras() != 0.0 {
                        if let Some(info) =
                            items[prev].owners.iter_mut().find(|o| o.path == owner.path)
                        {
                            info.right_bp += owner.right_bp;
                            info.right_margin += owner.right_margin;
                            width += owner.right_extras();
                        }
                    }
                }
            }
            items[a].width = 0.0;
        }
        let has_content = atoms.iter().any(|&a| {
            !items[a].is_space
                && !items[a].is_br
                && !(items[a].owners.is_empty()
                    && empty_inline_atom(get_box(b, &items[a].path)))
        });
        // Baseline geometry: strut from the container font,
        // each item's ascent/descent around the baseline.
        // Half-leading is measured from the normal line
        // height (1.2em), matching where glyphs paint.
        let strut_ascent = (b.styles.line_height(ctx)
            - b.styles.font_size * font_normal_lh_factor(&b.styles))
            / 2.0
            + b.styles.font_size * font_ascent_factor(&b.styles);
        let strut_descent = b.styles.line_height(ctx) - strut_ascent;
        let mut max_ascent = strut_ascent;
        let mut max_descent = strut_descent;
        let mut top_h = 0.0f32;
        let mut bottom_h = 0.0f32;
        for &a in &atoms {
            let item = &items[a];
            if item.is_space || item.is_br {
                continue;
            }
            if item.owners.is_empty() {
                match item.va {
                    VerticalAlign::Baseline | VerticalAlign::Sub
                    | VerticalAlign::Super => {
                        max_ascent =
                            max_ascent.max(item.ascent - item.shift + item.margin_top);
                        max_descent =
                            max_descent.max(item.descent + item.shift + item.margin_bottom);
                    }
                    VerticalAlign::Middle | VerticalAlign::TextTop
                    | VerticalAlign::TextBottom => {
                        let child = get_box(b, &item.path);
                        let y_rel =
                            va_placement_rel_baseline(child, b.styles.font_size, ctx);
                        max_ascent = max_ascent.max(item.margin_top - y_rel);
                        max_descent =
                            max_descent.max(y_rel + item.height + item.margin_bottom);
                    }
                    VerticalAlign::Top => {
                        top_h = top_h.max(item.height + item.margin_top + item.margin_bottom);
                    }
                    VerticalAlign::Bottom => {
                        bottom_h =
                            bottom_h.max(item.height + item.margin_top + item.margin_bottom);
                    }
                }
            } else {
                // Fragmented inline content: leaf ascent/descent
                // shifted by the alignment chain, owner font
                // content and vertical margins included.
                let mut asc = item.ascent - item.shift + item.margin_top;
                let mut desc = item.descent + item.shift + item.margin_bottom;
                for owner in &item.owners {
                    let owner_asc = (owner.line_height
                        - owner.font_size * owner.normal_lh_factor) / 2.0
                        + owner.font_size * owner.ascent_factor;
                    asc = asc.max(owner_asc - owner.shift + owner.margin_top);
                    desc = desc.max(
                        owner.line_height - owner_asc + owner.shift + owner.margin_bottom,
                    );
                }
                max_ascent = max_ascent.max(asc);
                max_descent = max_descent.max(desc);
            }
        }
        // Top/bottom-aligned boxes do not move the baseline
        // unless they are taller than the rest of the line;
        // then the line grows (baseline shifts down only for
        // a taller bottom-aligned box).
        let base_height = max_ascent + max_descent;
        let height = if has_content {
            base_height.max(top_h).max(bottom_h)
        } else if br_ended || _line_h > 0.5 {
            // A line ending in a forced break (or an empty
            // continuation line) still has the strut height.
            _line_h.max(b.styles.line_height(ctx))
        } else {
            0.0
        };
        let line_baseline = if has_content {
            max_ascent + (height - base_height).min((bottom_h - base_height).max(0.0))
        } else {
            strut_ascent
        };
        let (float_left, mut avail_w) = avail(cursor_y, floats);
        let rtl = b.styles.direction_rtl;
        if li == 0 {
            avail_w = (avail_w - first_line_indent).max(10.0);
        }
        let align = if li + 1 == line_count {
            match b.styles.text_align_last.as_deref() {
                Some("right") => TextAlign::Right,
                Some("end") => TextAlign::End,
                Some("center") => TextAlign::Center,
                Some("justify") => TextAlign::Justify,
                Some("left") => TextAlign::Left,
                Some("start") => TextAlign::Start,
                _ => align,
            }
        } else {
            align
        };
        let leftover = (avail_w - width).max(0.0);
        let mut x = content_x + float_left
            + line_offset
            + if li == 0 && !rtl { first_line_indent } else { 0.0 }
            + match align {
                TextAlign::Center => leftover / 2.0,
                TextAlign::Right => leftover,
                TextAlign::End => {
                    if rtl { 0.0 } else { leftover }
                }
                TextAlign::Start | TextAlign::Justify => {
                    if rtl { leftover } else { 0.0 }
                }
                TextAlign::Left => 0.0,
            };
        // Justify: spread leftover over spaces (not last line).
        let space_count = atoms.iter().filter(|&&a| items[a].is_space).count();
        let justify_extra = if align == TextAlign::Justify
            && (li + 1 < line_count
                || b.styles.text_align_last.as_deref() == Some("justify"))
            && space_count > 0
        {
            leftover / space_count as f32
        } else {
            0.0
        };
        // Atom-level bidi: reorder this line's items into
        // visual order, then place left-to-right.
        let visual_atoms: Vec<usize> = if b.styles.bidi_override {
            if rtl {
                atoms.iter().rev().copied().collect()
            } else {
                atoms.clone()
            }
        } else {
            let classes: Vec<u8> = atoms
                .iter()
                .map(|&a| crate::drivers::vesa::bidi::atom_class(&items[a].class_text))
                .collect();
            crate::drivers::vesa::bidi::visual_atom_order(&classes, rtl)
                .into_iter()
                .map(|i| atoms[i])
                .collect()
        };
        let first_atom = atoms.first().copied();
        for &a in &visual_atoms {
            let advance = items[a].advance();
            items[a].placed_x = x;
            // A collapsed leading space on the first text atom
            // of a line is removed (its width is already
            // excluded from the atom width, but the glyphs
            // paint after it): shift the atom left so the
            // first glyph sits at the line start. A
            // continuation line (line_offset > 0) keeps it as
            // the separator from the previous run.
            if Some(a) == first_atom && line_offset <= 0.0 {
                let child = get_box(b, &items[a].path);
                if child.text.as_deref()
                    .map(|t| t.starts_with(is_css_space)
                        && t.chars().any(|c| !is_css_space(c)))
                    .unwrap_or(false)
                    && matches!(child.styles.white_space,
                        WhiteSpace::Nowrap | WhiteSpace::Normal
                        | WhiteSpace::PreLine)
                {
                    items[a].placed_x -= text_width(child, " ");
                }
            }
            items[a].line = li;
            items[a].line_baseline_abs = cursor_y + line_baseline;
            let item = &items[a];
            let child_h = item.height + item.margin_top + item.margin_bottom;
            items[a].placed_y = cursor_y
                + if item.owners.is_empty() {
                    match item.va {
                        VerticalAlign::Top => {
                            // Text: the inline box top aligns
                            // with the line top; the content
                            // sits half-leading below it.
                            let child = get_box(b, &item.path);
                            item.margin_top
                                + if child.text.is_some() {
                                    (child.styles.line_height(ctx)
                                        - child.styles.font_size
                                            * font_normal_lh_factor(
                                                &child.styles))
                                        / 2.0
                                } else if decorated_text_only(child) {
                                    (child.styles.line_height(ctx)
                                        - child.styles.font_size
                                            * font_normal_lh_factor(
                                                &child.styles))
                                        / 2.0
                                        - child.border.top
                                        - child.padding.top
                                } else {
                                    0.0
                                }
                        }
                        VerticalAlign::Bottom => {
                            let child = get_box(b, &item.path);
                            height - child_h + item.margin_top
                                + if child.text.is_some() {
                                    (child.styles.line_height(ctx)
                                        - child.styles.font_size
                                            * font_normal_lh_factor(
                                                &child.styles))
                                        / 2.0
                                } else if decorated_text_only(child) {
                                    (child.styles.line_height(ctx)
                                        - child.styles.font_size
                                            * font_normal_lh_factor(
                                                &child.styles))
                                        / 2.0
                                        - child.border.top
                                        - child.padding.top
                                } else {
                                    0.0
                                }
                        }
                        VerticalAlign::Middle | VerticalAlign::TextTop
                        | VerticalAlign::TextBottom => {
                            let child = get_box(b, &item.path);
                            line_baseline
                                + va_placement_rel_baseline(child, b.styles.font_size, ctx)
                        }
                        VerticalAlign::Baseline | VerticalAlign::Sub
                        | VerticalAlign::Super => {
                            line_baseline - item.baseline_offset + item.shift
                        }
                    }
                } else {
                    line_baseline - item.baseline_offset + item.shift
                };
            x += advance;
            if items[a].is_space {
                x += justify_extra;
            }
        }
        if height > 0.0 {
            last_line_top = cursor_y;
            last_line_w = width;
            last_line_h = height;
        }
        cursor_y += height;
        total_h = cursor_y - top;
    }

    // Fragment rects for each expanded owner, per line.
    // (owner path, line, left, right, baseline_abs, info)
    let mut frags: Vec<(Vec<usize>, usize, f32, f32, f32, OwnerInfo)> = Vec::new();
    for item in &items {
        if item.is_br || item.width == 0.0 && item.is_space {
            continue;
        }
        for owner in &item.owners {
            let left = item.placed_x + owner.left_margin;
            let right = item.placed_x + item.advance() - owner.right_margin;
            if let Some(frag) = frags
                .iter_mut()
                .find(|f| f.0 == owner.path && f.1 == item.line)
            {
                frag.2 = frag.2.min(left);
                frag.3 = frag.3.max(right);
            } else {
                frags.push((
                    owner.path.clone(),
                    item.line,
                    left,
                    right,
                    item.line_baseline_abs,
                    owner.clone(),
                ));
            }
        }
    }
    // Owner absolute origins (first fragment) for converting
    // leaf/owner coordinates to parent-relative.
    let mut owner_origin: Vec<(Vec<usize>, f32, f32)> = Vec::new();
    for path in &owner_paths {
        let mut mine: Vec<&(Vec<usize>, usize, f32, f32, f32, OwnerInfo)> =
            frags.iter().filter(|f| &f.0 == path).collect();
        mine.sort_by_key(|f| f.1);
        if let Some(first) = mine.first() {
            let info = &first.5;
            let y = first.4 - info.font_size * info.ascent_factor - info.border_top - info.padding_top
                + info.shift;
            owner_origin.push((path.clone(), first.2, y));
        }
    }
    let parent_origin = |path: &[usize]| -> (f32, f32) {
        if path.len() <= 1 {
            (0.0, 0.0)
        } else {
            owner_origin
                .iter()
                .find(|(p, _, _)| p.as_slice() == &path[..path.len() - 1])
                .map(|(_, x, y)| (*x, *y))
                .unwrap_or((0.0, 0.0))
        }
    };
    // Write owner geometry + fragments.
    for path in &owner_paths {
        let mut mine: Vec<&(Vec<usize>, usize, f32, f32, f32, OwnerInfo)> =
            frags.iter().filter(|f| &f.0 == path).collect();
        mine.sort_by_key(|f| f.1);
        if mine.is_empty() {
            continue;
        }
        let (ox, oy) = owner_origin
            .iter()
            .find(|(p, _, _)| p == path)
            .map(|(_, x, y)| (*x, *y))
            .unwrap_or((0.0, 0.0));
        let frag_count = mine.len();
        let mut rects: Vec<InlineFragment> = Vec::new();
        let mut union_right = ox;
        let mut union_bottom = oy;
        for (fi, frag) in mine.iter().enumerate() {
            let info = &frag.5;
            let y = frag.4 - info.font_size * info.ascent_factor - info.border_top - info.padding_top
                + info.shift;
            let h = info.font_size
                + info.border_top
                + info.border_bottom
                + info.padding_top
                + info.padding_bottom;
            let first = fi == 0;
            let last = fi + 1 == frag_count;
            let sides = [true, last, true, first];
            rects.push(InlineFragment {
                x: frag.2 - ox,
                y: y - oy,
                w: (frag.3 - frag.2).max(0.0),
                h,
                sides,
            });
            union_right = union_right.max(frag.3);
            union_bottom = union_bottom.max(y + h);
        }
        let (px, py) = parent_origin(path);
        let owner = get_box_mut(b, path);
        owner.x = ox - px;
        owner.y = oy - py;
        owner.width = (union_right - ox).max(0.0);
        owner.height = (union_bottom - oy).max(0.0);
        owner.content_width =
            (owner.width - owner.border.horizontal() - owner.padding.horizontal()).max(0.0);
        owner.content_height =
            (owner.height - owner.border.vertical() - owner.padding.vertical()).max(0.0);
        owner.scroll_width = owner.width;
        owner.scroll_height = owner.height;
        owner.inline_fragments = rects;
    }
    // Write leaf/plain-atom positions parent-relative.
    for item in &items {
        let (px, py) = parent_origin(&item.path);
        let leaf_x = item.placed_x + item.left_extras() + item.margin_left;
        let leaf = get_box_mut(b, &item.path);
        leaf.x = leaf_x - px;
        leaf.y = item.placed_y - py;
        if item.is_space && item.width == 0.0 {
            leaf.width = 0.0;
        }
        if item.owners.is_empty() && item.path.len() == 1 {
            // Abspos descendants placed against the provisional
            // atom position shift to the final one.
            let (dx, dy) = (leaf.x - content_x, leaf.y - top);
            shift_escaping_abspos(leaf, dx, dy);
        }
    }
    (total_h, last_line_top, last_line_w, last_line_h)
}

// ---------------------------------------------------------------------
// Flex layout
// ---------------------------------------------------------------------

/// First baseline offset from the border-box top, if the box
/// has in-flow text content. Synthesized baseline (bottom
/// margin edge) is the caller's fallback.
fn first_baseline(b: &LayoutBox, ctx: &Ctx) -> Option<f32> {
    if let Some(base) = b.flex_baseline {
        return Some(base);
    }
    if b.tag == "br" {
        // A forced break still creates a line box with a
        // baseline (inline-block-baseline-016).
        return Some(b.styles.font_size * font_ascent_factor(&b.styles));
    }
    if b.text.is_some() {
        if is_whitespace_text(b) {
            return None;
        }
        // The atom is already shifted by vertical-align
        // sub/super/<length>; the line baseline is the
        // atom's baseline minus that shift.
        return Some(
            b.styles.font_size * font_ascent_factor(&b.styles)
                - va_baseline_shift(b, ctx),
        );
    }
    // The baseline of the first line box is set by its
    // baseline-aligned content (and the strut), not by a
    // top/bottom/middle-aligned subtree that happens to sit
    // higher: in the flexbox-baseline-multi-item reference
    // the big vertical-align:top word starts above the small
    // baseline word, and picking it by y alone moved the
    // whole inline-block. Prefer baseline-aligned children,
    // then smallest y/x.
    let mut best: Option<(u8, f32, f32, f32)> = None;
    for child in &b.children {
        // Legend content and floats are not in-flow line
        // boxes for baseline purposes.
        if child.box_type == BoxType::None
            || child.is_out_of_flow()
            || child.tag == "legend"
            || child.styles.float != Float::None
        {
            continue;
        }
        if let Some(base) = first_baseline(child, ctx) {
            let prio = if va_is_baselineish(child) { 0 } else { 1 };
            let cand = (prio, child.y, child.x, child.y + base);
            let better = best
                .map(|(p, y, x, _)| {
                    cand.0 < p
                        || (cand.0 == p
                            && (cand.1 < y - 0.5
                                || ((cand.1 - y).abs() <= 0.5
                                    && cand.2 < x)))
                })
                .unwrap_or(true);
            if better {
                best = Some(cand);
            }
        }
    }
    best.map(|(_, _, _, base)| base)
}

/// Last baseline offset from the border-box top.
fn last_baseline(b: &LayoutBox, ctx: &Ctx) -> Option<f32> {
    if let Some(base) = b.flex_last_baseline {
        return Some(base);
    }
    if b.tag == "br" {
        return Some(b.styles.font_size * font_ascent_factor(&b.styles));
    }
    if b.text.is_some() {
        if is_whitespace_text(b) {
            return None;
        }
        // The atom is already shifted by vertical-align
        // sub/super/<length>; the line baseline is the
        // atom's baseline minus that shift.
        return Some(
            b.styles.font_size * font_ascent_factor(&b.styles)
                - va_baseline_shift(b, ctx),
        );
    }
    // As first_baseline: baseline-aligned content sets the
    // last line box's baseline, not a bottom-aligned subtree
    // sitting lower.
    let mut best: Option<(u8, f32, f32, f32)> = None;
    for child in &b.children {
        // Legend content and floats are not in-flow line
        // boxes for baseline purposes.
        if child.box_type == BoxType::None
            || child.is_out_of_flow()
            || child.tag == "legend"
            || child.styles.float != Float::None
        {
            continue;
        }
        if let Some(base) = last_baseline(child, ctx) {
            let prio = if va_is_baselineish(child) { 0 } else { 1 };
            let cand = (prio, child.y, child.x, child.y + base);
            let better = best
                .map(|(p, y, x, _)| {
                    cand.0 < p
                        || (cand.0 == p
                            && (cand.1 > y + 0.5
                                || ((cand.1 - y).abs() <= 0.5
                                    && cand.2 < x)))
                })
                .unwrap_or(true);
            if better {
                best = Some(cand);
            }
        }
    }
    best.map(|(_, _, _, base)| base)
}

/// Baseline offset from the margin-box top for flex alignment.
fn flex_item_baseline(child: &LayoutBox, ctx: &Ctx) -> f32 {
    flex_item_baseline_kind(child, ctx, false)
}

fn flex_item_baseline_kind(child: &LayoutBox, ctx: &Ctx, last: bool) -> f32 {
    // An item with a vertical writing mode has no horizontal
    // baseline to align on the vertical cross axis: its
    // baseline is synthesized at its bottom margin edge
    // (both first and last).
    if child.styles.is_vertical() {
        return child.height + child.margin.vertical();
    }
    let found = if last {
        last_baseline(child, ctx)
    } else {
        first_baseline(child, ctx)
    };
    let base = found
        .filter(|base| *base <= child.height + 0.5)
        .unwrap_or(child.height + child.margin.bottom);
    child.margin.top + base
}

/// Baseline offset from the margin-box cross-start edge for
/// baseline alignment on a horizontal cross axis (logical
/// row container in a vertical writing mode).
/// `cross_start_is_end` is true when cross-start is the
/// physical right edge.
fn flex_item_baseline_cross(
    child: &LayoutBox,
    cross_start_is_end: bool,
    last: bool,
    ctx: &Ctx,
) -> f32 {
    let child_cross = child.width + child.margin.horizontal();
    if !child.styles.is_vertical() {
        // Orthogonal item: synthesized baseline at the
        // cross-start margin edge (first) or cross-end
        // margin edge (last).
        return if last { child_cross } else { 0.0 };
    }
    let block_start_is_right = child.styles.block_rtl();
    let margin_bs = if block_start_is_right {
        child.margin.right
    } else {
        child.margin.left
    };
    // Baseline position of the first/last text column, from
    // the laid-out text atoms: the column's centre is the
    // synthesized baseline for upright vertical text, and
    // close to it for rotated text. An atomic inline-level
    // box with no text (a lone inline-block) establishes a
    // line box whose baseline sits half the line-height
    // from the block-start edge (the strut: sideways and
    // upright ascent are both half an em, so the offset is
    // (line-height - font-size)/2 + font-size/2), or at
    // the atom's own baseline when that reaches further:
    // its centre for mixed/upright, its line-under edge
    // for sideways. That gives baseline-synthesis-002
    // (line-height:100px, font-size:0) a baseline in the
    // item's middle, -003 (line-height:0, 10px atom at the
    // block-start edge) one on that edge, and -004 (mixed,
    // 100px atom) one in the middle. Synthesizing from the
    // item width instead gets -002/-003 wrong.
    let sideways = child.styles.text_orientation_sideways;
    let mut best: Option<(f32, f32)> = None; // (dist from block-start, base)
    fn has_text(b: &LayoutBox) -> bool {
        (b.text.is_some() && !is_whitespace_text(b))
            || b.children.iter().any(has_text)
    }
    #[allow(clippy::too_many_arguments)]
    fn scan(
        b: &LayoutBox,
        off_x: f32,
        child_w: f32,
        margin_bs: f32,
        block_start_is_right: bool,
        sideways: bool,
        last: bool,
        ctx: &Ctx,
        best: &mut Option<(f32, f32)>,
    ) {
        for c in &b.children {
            let x = off_x + c.x;
            let atomic = c.text.is_none()
                && !c.is_out_of_flow()
                && c.box_type != BoxType::None
                && (matches!(
                    c.box_type,
                    BoxType::InlineBlock
                        | BoxType::InlineFlex
                        | BoxType::InlineGrid
                        | BoxType::InlineTable
                ) || is_replaced(c))
                && !has_text(c);
            if (c.text.is_some() && !is_whitespace_text(c)) || atomic {
                let pos = if atomic {
                    // Atom sits at the block-start edge of
                    // its line column; baseline distance
                    // from that edge as described above.
                    let strut = b.styles.line_height(ctx) / 2.0;
                    let atom_ascent = if sideways {
                        if block_start_is_right { c.width } else { 0.0 }
                    } else {
                        c.width / 2.0
                    };
                    let dist = strut.max(atom_ascent);
                    if block_start_is_right {
                        x + c.width - dist
                    } else {
                        x + dist
                    }
                } else {
                    x + c.width / 2.0
                };
                let base = margin_bs
                    + if block_start_is_right {
                        child_w - pos
                    } else {
                        pos
                    };
                let take = match *best {
                    None => true,
                    Some((prev, _)) => {
                        if last { base > prev } else { base < prev }
                    }
                };
                if take {
                    *best = Some((base, base));
                }
            }
            scan(
                c, x, child_w, margin_bs, block_start_is_right,
                sideways, last, ctx, best,
            );
        }
    }
    scan(
        child, 0.0, child.width, margin_bs,
        block_start_is_right, sideways, last, ctx, &mut best,
    );
    let base_from_block_start = match best {
        Some((_, base)) => base,
        // No atoms: synthesized baseline in the block
        // middle for mixed/upright text-orientation, at
        // the line-under edge for sideways (block-end in
        // vertical-rl, block-start in vertical-lr).
        None => {
            // No text or atomic content establishes a
            // baseline: synthesize by text orientation,
            // whether the box is empty or holds only
            // block-level content with no baseline.
            if child.styles.text_orientation_sideways {
                if block_start_is_right {
                    margin_bs + child.width
                } else {
                    margin_bs
                }
            } else {
                margin_bs + child.width / 2.0
            }
        }
    };
    if block_start_is_right == cross_start_is_end {
        base_from_block_start
    } else {
        child_cross - base_from_block_start
    }
}

/// flex-wrap: balance partition of `sizes` (outer hypothetical
/// main sizes, floored at zero by the caller) into `k` lines:
/// minimise the sum of squared line lengths (the spec's
/// squared-error objective); ties go to the partition with
/// the most items on the first line, then the second, etc.
/// Returns groups of positions into `sizes`.
fn balance_partition(sizes: &[f32], gap: f32, k: usize) -> Vec<Vec<usize>> {
    let n = sizes.len();
    if n == 0 || k == 0 {
        return Vec::new();
    }
    let k = k.min(n);
    let group_len = |from: usize, to: usize| -> f32 {
        sizes[from..to].iter().sum::<f32>()
            + gap * (to - from).saturating_sub(1) as f32
    };
    // dp[g][i] = (sum of squares, group sizes) for first i in g lines
    let mut dp: Vec<Vec<Option<(f32, Vec<usize>)>>> =
        vec![vec![None; n + 1]; k + 1];
    dp[0][0] = Some((0.0, Vec::new()));
    for g in 1..=k {
        for i in g..=n {
            let mut best: Option<(f32, Vec<usize>)> = None;
            for j in (g - 1)..i {
                let Some((prev_cost, prev_groups)) = &dp[g - 1][j] else {
                    continue;
                };
                let len = group_len(j, i);
                let cost = prev_cost + len * len;
                let mut groups = prev_groups.clone();
                groups.push(i - j);
                let better = match &best {
                    None => true,
                    Some((bc, bg)) => {
                        cost < bc - 0.01
                            || ((cost - bc).abs() <= 0.01 && groups > *bg)
                    }
                };
                if better {
                    best = Some((cost, groups));
                }
            }
            dp[g][i] = best;
        }
    }
    match &dp[k][n] {
        Some((_, groups)) => {
            let mut out = Vec::new();
            let mut start = 0;
            for &g in groups {
                out.push((start..start + g).collect());
                start += g;
            }
            out
        }
        None => vec![(0..n).collect()],
    }
}

/// Physical flex axes for a container: (main axis horizontal?,
/// main-start at physical end?, cross-start at physical end?).
fn flex_axes(b: &LayoutBox) -> (bool, bool, bool) {
    use FlexDirection::*;
    use WritingMode::*;
    let rtl = b.styles.direction_rtl;
    let (row, reverse) = match (b.styles.writing_mode, b.styles.flex_direction) {
        (HorizontalTb, Row) => (true, rtl),
        (HorizontalTb, RowReverse) => (true, !rtl),
        (HorizontalTb, Column) => (false, false),
        (HorizontalTb, ColumnReverse) => (false, true),
        (VerticalRl, Row) => (false, rtl),
        (VerticalRl, RowReverse) => (false, !rtl),
        (VerticalRl, Column) => (true, true),
        (VerticalRl, ColumnReverse) => (true, false),
        (VerticalLr, Row) => (false, rtl),
        (VerticalLr, RowReverse) => (false, !rtl),
        (VerticalLr, Column) => (true, false),
        (VerticalLr, ColumnReverse) => (true, true),
        // sideways-rl: inline top-to-bottom, block right-to-left;
        // sideways-lr: inline bottom-to-top, block left-to-right.
        (SidewaysRl, Row) => (false, rtl),
        (SidewaysRl, RowReverse) => (false, !rtl),
        (SidewaysRl, Column) => (true, true),
        (SidewaysRl, ColumnReverse) => (true, false),
        (SidewaysLr, Row) => (false, !rtl),
        (SidewaysLr, RowReverse) => (false, rtl),
        (SidewaysLr, Column) => (true, false),
        (SidewaysLr, ColumnReverse) => (true, true),
    };
    // Cross-start side: for a row flex container it is the
    // block-start side, for column the inline-start side.
    let cross_start_is_end = match (b.styles.writing_mode, b.styles.flex_direction) {
        (HorizontalTb, Row | RowReverse) => false,
        (HorizontalTb, Column | ColumnReverse) => rtl,
        (VerticalRl | SidewaysRl, Row | RowReverse) => true,
        (VerticalLr | SidewaysLr, Row | RowReverse) => false,
        (VerticalRl | VerticalLr | SidewaysRl, Column | ColumnReverse) => rtl,
        (SidewaysLr, Column | ColumnReverse) => !rtl,
    };
    (row, reverse, cross_start_is_end)
}

/// Any descendant (or the box itself) with a percentage
/// height/min/max-height/top/bottom, which needs a definite
/// containing height to resolve against.
fn subtree_has_percent_height(b: &LayoutBox) -> bool {
    let pct = |v: &Option<String>| v.as_ref().map(|s| s.contains('%')).unwrap_or(false);
    pct(&b.styles.height)
        || pct(&b.styles.min_height)
        || pct(&b.styles.max_height)
        || pct(&b.styles.top)
        || pct(&b.styles.bottom)
        || b.children.iter().any(subtree_has_percent_height)
}

fn subtree_has_definite_min_height(b: &LayoutBox, depth: usize) -> bool {
    if depth > 6 {
        return false;
    }
    if b.styles.min_height.as_ref()
        .map(|h| !h.contains('%') && sizing_keyword(h).is_none())
        .unwrap_or(false)
    {
        return true;
    }
    b.children.iter().any(|c| subtree_has_definite_min_height(c, depth + 1))
}

fn layout_flex(
    b: &mut LayoutBox,
    definite_height: Option<f32>,
    height_indefinite: bool,
    ctx: &Ctx,
    abs_cb: AbsCb,
    abs_pos: (f32, f32),
) -> f32 {
    b.flex_baseline = None;
    b.flex_last_baseline = None;
    if b.styles.webkit_box {
        // Old flexbox has no wrapping; flex-wrap: balance
        // does not apply to a -webkit-box.
        b.styles.flex_wrap = false;
        b.styles.flex_wrap_reverse = false;
        b.styles.flex_wrap_balance = false;
    }
    // display:contents children generate no box: their
    // children become flex items themselves.
    {
        let mut flat: Vec<LayoutBox> = Vec::with_capacity(b.children.len());
        fn push_flat(child: LayoutBox, out: &mut Vec<LayoutBox>) {
            if child.styles.display_contents && child.text.is_none() {
                for grandchild in child.children {
                    push_flat(grandchild, out);
                }
            } else {
                out.push(child);
            }
        }
        for child in b.children.drain(..) {
            push_flat(child, &mut flat);
        }
        b.children = flat;
    }
    remove_pure_whitespace_text(b);
    split_text_children(b);
    // Anonymous text runs become flex items: merge consecutive text
    // atoms into one item box so words don't become separate items.
    merge_text_items(b);
    // Flex items are blockified (inline -> block), including
    // ::before/::after generated boxes.
    for child in &mut b.children {
        if !child.is_out_of_flow() && child.box_type != BoxType::None {
            // Flex items establish an independent formatting
            // context (float containment, no margin collapse).
            child.styles.flow_root = true;
        }
        if (child.box_type == BoxType::Inline && child.text.is_none())
            || (child.box_type == BoxType::InlineBlock && child.inline_decorated)
        {
            // The second case is an originally-inline box
            // (e.g. a ::before/::after with a background)
            // that was made atomic for inline layout; as a
            // flex item it blockifies, so its height is the
            // line height, not the inline font height.
            child.box_type = BoxType::Block;
            child.inline_decorated = false;
            // Stale inline fragments from a measurement pass
            // as an inline box must not suppress the block
            // background/border paint (e.g. ::before/::after
            // generated boxes as flex items).
            child.inline_fragments.clear();
            child.styles.display = BoxType::Block;
        }
        if child.box_type == BoxType::InlineTable {
            child.box_type = BoxType::Table;
            child.styles.display = BoxType::Table;
        }
        // Flex items establish a BFC; float/clear don't apply,
        // and neither does vertical-align (it must not shift
        // the item's content).
        child.styles.flow_root = true;
        child.styles.float = Float::None;
        child.styles.clear = String::new();
        child.styles.vertical_align = VerticalAlign::Baseline;
        child.styles.vertical_align_len = None;
        // Anonymous text directly in the item carries the
        // item's vertical-align in its styles; reset that too.
        // Text flattened out of an inline element (span.super)
        // keeps that element's alignment, as do nested inline
        // boxes. Text whose dom_path is the item's own is the
        // item's content even when the item is itself an
        // inline element (span flex item with vertical-align:
        // flex-item-vertical-align), so reset that as well.
        for grandchild in &mut child.children {
            if grandchild.text.is_some()
                && (!grandchild.text_va_own
                    || grandchild.dom_path == child.dom_path)
            {
                grandchild.styles.vertical_align = VerticalAlign::Baseline;
                grandchild.styles.vertical_align_len = None;
            }
        }
    }
    let content_x = b.border.left + b.padding.left;
    let content_y = b.border.top + b.padding.top;
    let content_w = b.content_width;
    let content_h_def = definite_height.map(|h| (h - extras_h(b)).max(0.0));
    let (row, reverse, cross_start_is_end) = flex_axes(b);
    // Definite min/max-height (content-box sizes). A definite
    // min-height establishes a definite size for percentage
    // descendants; max-height clamps the used size.
    let minmax_h = |raw: &Option<String>| -> Option<f32> {
        let raw = raw.as_ref()?;
        if sizing_keyword(raw).is_some() || raw.contains('%') {
            return None;
        }
        eval(raw, 0.0, b.styles.font_size, ctx).map(|v| {
            if b.styles.box_sizing_border {
                (v - extras_h(b)).max(0.0)
            } else {
                // The scrollbar gutter sits inside the
                // content-box min/max size (as in
                // clamp_height), so the content available
                // to items is the size minus the gutter.
                (v - b.gutter[0] - b.gutter[2]).max(0.0)
            }
        })
    };
    let min_h_def = minmax_h(&b.styles.min_height);
    // When min-height exceeds max-height, max-height is
    // ignored (treated as min-height).
    let max_h_def = minmax_h(&b.styles.max_height)
        .map(|m| m.max(min_h_def.unwrap_or(0.0)));
    // Percentage-height basis for items.
    // Min-height alone does not make percentage main sizes
    // resolvable; it establishes definiteness through the
    // stretch/line-cross path instead.
    let pct_h_def = if height_indefinite { None } else { content_h_def.or(max_h_def) };
    // Percentage height / flex-basis resolve only against a
    // definite container height, not max-height.
    let basis_pct_h = if height_indefinite { None } else { content_h_def };
    let pct_max_only = !height_indefinite && content_h_def.is_none() && max_h_def.is_some();
    // Gaps follow the logical axes, not the physical ones:
    // column-gap separates items along the inline axis
    // (between items in a row container, between lines in a
    // column container), row-gap along the block axis.
    // Percentage bases are the inline/block content sizes.
    // A percentage gap against an indefinite container size
    // in its axis is treated as normal (0): basis 0 makes
    // gap_value resolve the percentage to 0 while lengths
    // still apply. Width definiteness is tracked on the box
    // (a vertical container's auto width is its indefinite
    // block size; a shrink-to-fit width is indefinite too).
    let width_basis = if b.width_definite { content_w } else { 0.0 };
    let height_basis = if height_indefinite {
        0.0
    } else {
        content_h_def.unwrap_or(0.0)
    };
    let block_size = if b.styles.writing_mode == WritingMode::HorizontalTb {
        height_basis
    } else {
        width_basis
    };
    // Percentage column-gap resolves against the used inline
    // size even when that size was indefinite for intrinsic
    // sizing (only row-gap against an indefinite block size
    // is treated as normal). The used width is always known
    // here; a vertical container's used height is estimated
    // from its content (gaps at their intrinsic, 0% size).
    let inline_used = if b.styles.writing_mode == WritingMode::HorizontalTb {
        content_w
    } else if let Some(h) = content_h_def {
        h
    } else if b.styles.column_gap.as_ref().map(|g| g.contains('%')).unwrap_or(false) {
        (natural_height_raw(b, b.width, ctx) - extras_estimate_h(b, ctx)).max(0.0)
    } else {
        0.0
    };
    let logical_row = matches!(
        b.styles.flex_direction,
        FlexDirection::Row | FlexDirection::RowReverse
    );
    let (main_gap, cross_gap) = if logical_row {
        (
            gap_value(&b.styles.column_gap, b, inline_used, ctx),
            gap_value(&b.styles.row_gap, b, block_size, ctx),
        )
    } else {
        (
            gap_value(&b.styles.row_gap, b, block_size, ctx),
            gap_value(&b.styles.column_gap, b, inline_used, ctx),
        )
    };
    // Item indices in order-modified document order.
    // visibility:collapse items take no main-axis space; in a
    // single-line container they still establish the line's
    // cross size (the strut), in a multi-line container they
    // are treated as display:none.
    let mut items: Vec<usize> = (0..b.children.len())
        .filter(|&i| {
            b.children[i].box_type != BoxType::None
                && !b.children[i].is_out_of_flow()
                && !b.children[i].styles.visibility_collapse
        })
        .collect();
    items.sort_by_key(|&i| b.children[i].styles.order);
    let mut collapsed: Vec<usize> = (0..b.children.len())
        .filter(|&i| {
            b.children[i].box_type != BoxType::None
                && !b.children[i].is_out_of_flow()
                && b.children[i].styles.visibility_collapse
        })
        .collect();
    collapsed.sort_by_key(|&i| b.children[i].styles.order);
    if items.is_empty() && collapsed.is_empty() {
        return 0.0;
    }
    // Column wrap wraps against a definite height, or a
    // definite max-height when height is auto. Min-height
    // alone never causes wrapping: the auto height fits the
    // content and is then clamped up to min-height.
    // Percentage column-gap resolved against the used inline
    // size can force wrapping against that size even though
    // it was indefinite for intrinsic sizing.
    let pct_col_gap_wrap = b.styles.is_vertical()
        && logical_row
        && b.styles.flex_wrap
        && content_h_def.is_none()
        && b.styles.column_gap.as_ref().map(|g| g.contains('%')).unwrap_or(false);
    let wrap_main_h = if pct_col_gap_wrap {
        Some(inline_used)
    } else if height_indefinite {
        None
    } else {
        content_h_def
    }
    .or_else(|| if !row && b.styles.flex_wrap { max_h_def } else { None });
    let mut container_main = if row { content_w } else { wrap_main_h.unwrap_or(f32::INFINITY) };
    // Set when the column main size comes from max-height
    // shrinking: item main sizes stay indefinite for
    // percentage descendants.
    let mut main_from_max = false;
    let container_cross = if row {
        let cc = match (content_h_def, min_h_def) {
            (Some(h), Some(m)) => Some(h.max(m)),
            (h, m) => h.or(m),
        };
        match (cc, max_h_def) {
            (Some(h), Some(m)) => Some(h.min(m)),
            (h, _) => h,
        }
    } else {
        Some(content_w)
    };

    {
        let inline_basis = if b.styles.is_vertical() {
            content_h_def
        } else {
            Some(content_w)
        };
        if inline_basis.is_some() {
            for child in b.children.iter_mut() {
                if !child.is_out_of_flow() {
                    child.pct_inline_basis = inline_basis;
                }
            }
        }
    }
    // Hypothetical main sizes: flex base size clamped by the
    // item's min/max main size (automatic minimum included).
    // Balancing column container: items are measured with an
    // available cross size of one balanced column, not the
    // whole container width (balance-available-size).
    let balance_avail_cross: Option<f32> =
        if b.styles.flex_wrap_balance && !row {
            let k = b.styles.flex_line_count.unwrap_or(1).max(1);
            Some(((content_w - cross_gap * (k - 1) as f32) / k as f32).max(0.0))
        } else {
            None
        };
    // Balancing row container: each line's cross size is the
    // available size items are measured/laid out against
    // (balance-available-size-002: vertical items wrap into
    // the per-line height, widening them).
    let balance_avail_cross_row: Option<f32> =
        if b.styles.flex_wrap_balance && row {
            match (container_cross, b.styles.flex_line_count) {
                (Some(cc), Some(k)) if k > 1 => {
                    Some(((cc - cross_gap * (k - 1) as f32) / k as f32).max(0.0))
                }
                _ => None,
            }
        } else {
            None
        };
    let mut balance_fit_w: Vec<Option<f32>> = Vec::new();
    let mut balance_fit_h: Vec<Option<f32>> = Vec::new();
    let mut hypo: Vec<f32> = Vec::new(); // border-box main size
    let mut bases: Vec<f32> = Vec::new(); // flex base sizes (unclamped)
    let mut floors: Vec<f32> = Vec::new();
    let mut ceils: Vec<f32> = Vec::new();
    for &i in &items {
        let child = &b.children[i];
        let mut fit_w: Option<f32> = None;
        let mut fit_h: Option<f32> = None;
        let basis = if let Some(avail) = balance_avail_cross_row {
            if child.styles.height.is_none() && child.styles.width.is_none() && child.styles.flex_basis.is_none() {
                let avail = (avail - margin_estimate_v_basis(child, content_w, ctx)).max(0.0);
                fit_h = Some(avail);
                natural_width_content_raw(child, Some(avail), Some(avail), ctx)
            } else {
                flex_basis_size(child, b, row, container_main, content_w, basis_pct_h, ctx)
            }
        } else if let Some(avail) = balance_avail_cross {
            if child.styles.width.is_none()
                && child.styles.flex_basis.is_none()
                && child.styles.height.is_none()
            {
                let avail = (avail - margin_estimate(child, ctx)).max(0.0);
                let max_c = natural_width(child, ctx);
                let min_c = min_content_width(child, ctx);
                let w = max_c.min(min_c.max(avail));
                fit_w = Some(w);
                natural_height_at_width(child, w, ctx)
            } else {
                flex_basis_size(child, b, row, container_main, content_w, basis_pct_h, ctx)
            }
        } else {
            flex_basis_size(child, b, row, container_main, content_w, basis_pct_h, ctx)
        };
        balance_fit_w.push(fit_w);
        balance_fit_h.push(fit_h);
        let floor = flex_main_floor(child, b, row, content_w, pct_h_def, ctx);
        let ceil = flex_main_max_explicit(child, b, row, content_w, pct_h_def, ctx)
            .unwrap_or(f32::INFINITY)
            .max(floor);
        floors.push(floor);
        ceils.push(ceil);
        bases.push(basis);
        hypo.push(basis.clamp(floor, ceil));
    }
    // Column container with auto height: a definite
    // max-height smaller than the hypothetical total makes
    // items flex against it (main sizes indefinite); a
    // definite min-height larger than the total makes them
    // flex/justify against it (definite percentage basis).
    if !row && !b.styles.flex_wrap && content_h_def.is_none() {
        let total: f32 = hypo.iter().sum::<f32>()
            + items.iter().map(|&i| main_margins(&b.children[i], row, ctx)).sum::<f32>()
            + main_gap * (items.len().saturating_sub(1)) as f32;
        if let Some(m) = max_h_def {
            if total > m {
                container_main = m;
                main_from_max = true;
            }
        }
        if !main_from_max {
            if let Some(m) = min_h_def {
                if total < m {
                    container_main = m;
                } else {
                    // Content taller than min-height: no
                    // definite main size to flex against.
                    container_main = f32::INFINITY;
                }
            }
        }
    }
    // Break into lines (wrap only when main size is definite).
    let mut lines: Vec<Vec<usize>> = Vec::new(); // positions into items
    let mut cur: Vec<usize> = Vec::new();
    let mut cur_main = 0.0f32;
    for (pos, &i) in items.iter().enumerate() {
        let m = hypo[pos] + main_margins_basis(&b.children[i], row, content_w, ctx);
        // Balancing floors outer hypothetical sizes at zero
        // when counting lines (balance-negative-margin).
        let m = if b.styles.flex_wrap_balance { m.max(0.0) } else { m };
        let added = if cur.is_empty() { m } else { m + main_gap };
        if b.styles.flex_wrap
            && container_main.is_finite()
            && !cur.is_empty()
            && cur_main + added > container_main + 0.5
        {
            lines.push(core::mem::take(&mut cur));
            cur_main = m;
            cur.push(pos);
        } else {
            cur_main += added;
            cur.push(pos);
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    // flex-wrap: balance — repartition into at least as many
    // lines as greedy wrapping needs, and at least
    // flex-line-count lines, minimising squared error. With
    // an indefinite main size (column balance) the line
    // count alone drives the split.
    if b.styles.flex_wrap_balance && items.len() > 1 {
        let greedy = if container_main.is_finite() { lines.len() } else { 1 };
        let k = greedy
            .max(b.styles.flex_line_count.unwrap_or(0))
            .min(items.len());
        if k > 1 {
            // Outer hypothetical sizes floored at zero
            // (balance-negative-margin).
            let sizes: Vec<f32> = (0..items.len())
                .map(|pos| {
                    (hypo[pos] + main_margins(&b.children[items[pos]], row, ctx)).max(0.0)
                })
                .collect();
            lines = balance_partition(&sizes, main_gap, k);
        }
    }

    // visibility:collapse struts: lay out as if visible to
    // find each collapsed item's initial line, whose cross
    // size becomes its strut; then it migrates to the line
    // it falls in once its main size is zero, carrying the
    // strut with it (flexbox-collapsed-item-horiz-002).
    // struts[line] = (strut cross, Option<baseline ascent>)
    let mut struts: Vec<Vec<(f32, Option<f32>)>> = vec![Vec::new(); lines.len()];
    if !collapsed.is_empty() {
        // All items in order-modified order, with hypo sizes.
        let mut seq: Vec<(usize, f32, bool)> = Vec::new(); // (child, hypo, collapsed?)
        for (pos, &i) in items.iter().enumerate() {
            seq.push((i, hypo[pos], false));
        }
        for &i in &collapsed {
            let basis = flex_basis_size(
                &b.children[i], b, row, container_main, content_w,
                basis_pct_h, ctx,
            );
            let size = clamp_main(&b.children[i], b, basis, row, content_w, pct_h_def, ctx);
            seq.push((i, size, true));
        }
        seq.sort_by_key(|&(i, _, _)| (b.children[i].styles.order, i));
        // Pre-layout at hypothetical main sizes for cross sizes.
        let mut cross_of: Vec<f32> = Vec::new();
        let mut base_of: Vec<Option<f32>> = Vec::new();
        for &(i, size, _) in &seq {
            let dims = if row {
                Dimensions {
                    width: content_w,
                    height: pct_h_def,
                    forced_width: Some(size),
                    forced_height: None,
                    shrink: true,
                    indefinite_height: false,
                    pct_max_only: false,
                }
            } else {
                Dimensions {
                    width: content_w,
                    height: pct_h_def,
                    forced_width: None,
                    forced_height: if container_main.is_finite()
                        || flex_main_size_definite(&b.children[i], container_main)
                    {
                        Some(size)
                    } else {
                        None
                    },
                    shrink: true,
                    indefinite_height: false,
                    pct_max_only: false,
                }
            };
            let child = &mut b.children[i];
            child.x = content_x;
            child.y = content_y;
            calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + content_y), &[]);
            cross_of.push(if row {
                child.height + child.margin.vertical()
            } else {
                child.width + child.margin.horizontal()
            });
            let align = resolve_align(
                child,
                child.styles.align_self.unwrap_or(b.styles.align_items),
                row,
            );
            base_of.push(if row && align == Align::Baseline {
                Some(flex_item_baseline(child, ctx))
            } else {
                None
            });
        }
        // Initial lines (greedy, collapsed at full main size).
        let mut init_line: Vec<usize> = vec![0; seq.len()];
        {
            let mut line_idx = 0usize;
            let mut cur_main = 0.0f32;
            let mut cur_count = 0usize;
            for (sp, &(i, size, _)) in seq.iter().enumerate() {
                let m = size + main_margins_basis(&b.children[i], row, content_w, ctx);
                let added = if cur_count == 0 { m } else { m + main_gap };
                if b.styles.flex_wrap
                    && container_main.is_finite()
                    && cur_count > 0
                    && cur_main + added > container_main + 0.5
                {
                    line_idx += 1;
                    cur_main = m;
                    cur_count = 1;
                } else {
                    cur_main += added;
                    cur_count += 1;
                }
                init_line[sp] = line_idx;
            }
        }
        let n_init = init_line.iter().max().map(|m| m + 1).unwrap_or(0);
        let mut init_cross = vec![0.0f32; n_init];
        let mut init_ascent: Vec<Option<f32>> = vec![None; n_init];
        let mut init_descent = vec![0.0f32; n_init];
        for sp in 0..seq.len() {
            let li = init_line[sp];
            init_cross[li] = init_cross[li].max(cross_of[sp]);
            if let Some(base) = base_of[sp] {
                init_ascent[li] =
                    Some(init_ascent[li].map(|m: f32| m.max(base)).unwrap_or(base));
                init_descent[li] = init_descent[li].max(cross_of[sp] - base);
            }
        }
        for li in 0..n_init {
            if let Some(ascent) = init_ascent[li] {
                init_cross[li] = init_cross[li].max(ascent + init_descent[li]);
            }
        }
        // Strut formation happens after align-content: stretch
        // has grown the initial lines to fill a definite
        // container cross size (collapsed-item-horiz-003).
        if b.styles.align_content == Justify::Stretch && n_init > 0 {
            if let Some(cc) = container_cross {
                let total_init: f32 = init_cross.iter().sum::<f32>()
                    + cross_gap * (n_init.saturating_sub(1)) as f32;
                if cc > total_init {
                    let grow = (cc - total_init) / n_init as f32;
                    for c in init_cross.iter_mut() {
                        *c += grow;
                    }
                }
            }
        }
        // Final line for each sequence position: non-collapsed
        // items know their line from `lines`; a collapsed item
        // belongs to the line of the preceding item (its zero
        // main size fits there), or the first line.
        let mut line_of_pos: Vec<usize> = vec![0; items.len()];
        for (li, line) in lines.iter().enumerate() {
            for &pos in line {
                line_of_pos[pos] = li;
            }
        }
        let mut cur_line = 0usize;
        for (sp, &(i, _, is_collapsed)) in seq.iter().enumerate() {
            if is_collapsed {
                let li = init_line[sp];
                struts[cur_line].push((init_cross[li], init_ascent[li]));
                let child = &mut b.children[i];
                child.x = content_x;
                child.y = content_y;
            } else if let Some(pos) = items.iter().position(|&x| x == i) {
                cur_line = line_of_pos[pos];
            }
        }
    }

    // Resolve flexible lengths + lay out items; collect line cross.
    let mut line_cross: Vec<f32> = Vec::new();
    let mut line_baseline: Vec<Option<f32>> = Vec::new();
    let mut line_descent: Vec<f32> = Vec::new();
    let mut line_last_baseline: Vec<Option<f32>> = Vec::new();
    let mut line_last_descent: Vec<f32> = Vec::new();
    let mut line_baseline_cross: Vec<f32> = Vec::new();
    let mut line_last_baseline_cross: Vec<f32> = Vec::new();
    let mut line_main_used: Vec<f32> = Vec::new();
    let mut line_sizes: Vec<Vec<f32>> = Vec::new();
    for (li, line) in lines.iter().enumerate() {
        let gaps = main_gap * (line.len().saturating_sub(1)) as f32;
        let margins: f32 = line.iter().map(|&p| main_margins_basis(&b.children[items[p]], row, content_w, ctx)).sum();
        let mut sizes: Vec<f32> = line.iter().map(|&p| hypo[p]).collect();
        if container_main.is_finite() {
            // Resolve flexible lengths with freezing: distribute
            // free space, freeze items that hit their min/max,
            // redistribute among the rest.
            let base_sum: f32 = sizes.iter().sum();
            let growing = base_sum + gaps + margins < container_main;
            let mut frozen: Vec<bool> = line
                .iter()
                .map(|&p| {
                    let c = &b.children[items[p]];
                    if growing { c.styles.flex_grow <= 0.0 } else { c.styles.flex_shrink <= 0.0 }
                })
                .collect();
            for _ in 0..=line.len() {
                let used: f32 = line
                    .iter()
                    .enumerate()
                    .map(|(k, &p)| if frozen[k] { sizes[k] } else { bases[p] })
                    .sum::<f32>()
                    + gaps
                    + margins;
                let free = container_main - used;
                if free.abs() < 0.01 {
                    break;
                }
                if (growing && free < 0.0) || (!growing && free > 0.0) {
                    break;
                }
                let mut total_factor = 0.0f32;
                for (k, &p) in line.iter().enumerate() {
                    if frozen[k] {
                        continue;
                    }
                    let c = &b.children[items[p]];
                    total_factor += if growing {
                        c.styles.flex_grow
                    } else {
                        c.styles.flex_shrink * bases[p]
                    };
                }
                if total_factor <= 0.0 {
                    break;
                }
                // Sum of flex factors below 1 distributes only
                // that fraction of the free space.
                let factor_sum: f32 = line
                    .iter()
                    .enumerate()
                    .filter(|(k, _)| !frozen[*k])
                    .map(|(_, &p)| {
                        let c = &b.children[items[p]];
                        if growing { c.styles.flex_grow } else { c.styles.flex_shrink }
                    })
                    .sum();
                let distributable = if factor_sum < 1.0 {
                    free * factor_sum
                } else {
                    free
                };
                let mut froze_any = false;
                for (k, &p) in line.iter().enumerate() {
                    if frozen[k] {
                        continue;
                    }
                    let c = &b.children[items[p]];
                    let factor = if growing {
                        c.styles.flex_grow
                    } else {
                        c.styles.flex_shrink * bases[p]
                    };
                    // Infinite factors share all the free
                    // space equally; finite factors get none.
                    let share = if total_factor.is_infinite() {
                        if factor.is_infinite() {
                            let n_inf = line
                                .iter()
                                .enumerate()
                                .filter(|(kk, pp)| {
                                    !frozen[*kk] && {
                                        let cc = &b.children[items[**pp]];
                                        if growing {
                                            cc.styles.flex_grow.is_infinite()
                                        } else {
                                            (cc.styles.flex_shrink * bases[**pp]).is_infinite()
                                        }
                                    }
                                })
                                .count()
                                .max(1);
                            1.0 / n_inf as f32
                        } else {
                            0.0
                        }
                    } else {
                        factor / total_factor
                    };
                    let target = bases[p] + distributable * share;
                    let clamped = target.clamp(floors[p], ceils[p]);
                    sizes[k] = clamped;
                    if (clamped - target).abs() > 0.01 {
                        frozen[k] = true;
                        froze_any = true;
                    }
                }
                if !froze_any {
                    break;
                }
                // Frozen items keep their clamped size; unfrozen
                // restart from hypothetical next iteration.
                for (k, &p) in line.iter().enumerate() {
                    if !frozen[k] {
                        sizes[k] = hypo[p];
                    }
                }
                // (sizes of unfrozen items are recomputed from
                // their base size next iteration)
            }
        }
        // Lay out each item at its final main size.
        let mut cross = 0.0f32;
        let mut used = gaps + margins;
        for (k, &p) in line.iter().enumerate() {
            let i = items[p];
            let size = clamp_main(&b.children[i], b, sizes[k], row, content_w, pct_h_def, ctx);
            used += size;
            let dims = if row {
                Dimensions {
                    width: content_w,
                    height: pct_h_def,
                    forced_width: Some(size),
                    forced_height: balance_fit_h[p],
                    shrink: true,
                    indefinite_height: false,
                    pct_max_only: false,
                }
            } else {
                // Column: cross = width. Stretch is applied at
                // placement time against the line's cross size
                // (not the container width, which is wrong for
                // multi-line column wrap). The final main size
                // is forced; it is definite for percentage
                // descendants only when it comes from a definite
                // basis/specified size, a definite container, an
                // explicit min/max clamp, or min-height.
                let forced_w = balance_fit_w[p];
                let basis_main = pct_h_def.unwrap_or(f32::INFINITY);
                let explicit_clamp = flex_main_min_explicit(
                    &b.children[i], b, false, content_w, pct_h_def, ctx,
                )
                .map(|m| (size - m).abs() < 0.01)
                .unwrap_or(false)
                    || flex_main_max_explicit(
                        &b.children[i], b, false, content_w, pct_h_def, ctx,
                    )
                    .map(|m| (size - m).abs() < 0.01)
                    .unwrap_or(false);
                let main_definite = !main_from_max
                    && (flex_main_definite(
                        &b.children[i], false, basis_main, content_w, pct_h_def, ctx,
                    ) || (content_h_def.is_some() && !height_indefinite)
                        || explicit_clamp
                        || (min_h_def.is_some() && container_main.is_finite()));
                Dimensions {
                    width: content_w,
                    height: pct_h_def,
                    forced_width: forced_w,
                    forced_height: Some(size),
                    shrink: true,
                    indefinite_height: !main_definite,
                    pct_max_only: pct_max_only,
                }
            };
            let child = &mut b.children[i];
            child.x = content_x;
            child.y = content_y;
            calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + content_y), &[]);
            let child_cross = if row {
                child.height + child.margin.vertical()
            } else {
                child.width + child.margin.horizontal()
            };
            cross = cross.max(child_cross);
        }
        // Baseline-aligned items (row flex): the line cross
        // size must fit the largest ascent plus the largest
        // descent, for the first-baseline and last-baseline
        // groups separately. Collapsed items participate in
        // the first-baseline group for cross sizing only.
        for &(strut_cross, _) in &struts[li] {
            cross = cross.max(strut_cross);
        }
        let mut baseline_max: Option<f32> = None;
        let mut descent_max = 0.0f32;
        let mut last_baseline_max: Option<f32> = None;
        let mut last_descent_max = 0.0f32;
        let mut baseline_cross_max = 0.0f32;
        let mut last_baseline_cross_max = 0.0f32;
        if row || logical_row {
            for &p in line {
                let i = items[p];
                let align = resolve_flex_align(
                    &b.children[i],
                    b.children[i].styles.align_self.unwrap_or(b.styles.align_items),
                    row,
                    cross_start_is_end ^ b.styles.flex_wrap_reverse,
                    cross_start_is_end,
                    logical_row,
                );
                if align == Align::Baseline || align == Align::LastBaseline {
                    let child = &b.children[i];
                    let last = align == Align::LastBaseline;
                    // Base measured from the cross-start
                    // margin edge (top on a vertical cross
                    // axis, cross-start side on a horizontal
                    // one).
                    let (base, child_cross) = if row {
                        (
                            flex_item_baseline_kind(child, ctx, last),
                            child.height + child.margin.vertical(),
                        )
                    } else {
                        (
                            flex_item_baseline_cross(
                                child, cross_start_is_end, last, ctx,
                            ),
                            child.width + child.margin.horizontal(),
                        )
                    };
                    if last {
                        last_baseline_max = Some(last_baseline_max.map(|m: f32| m.max(base)).unwrap_or(base));
                        last_descent_max = last_descent_max.max(child_cross - base);
                    } else {
                        baseline_max = Some(baseline_max.map(|m: f32| m.max(base)).unwrap_or(base));
                        descent_max = descent_max.max(child_cross - base);
                    }
                }
            }
            // A collapsed item's strut establishes the line's
            // cross size only; it does not shift the baseline
            // anchor the visible items align to.
            for &(strut_cross, _) in &struts[li] {
                cross = cross.max(strut_cross);
            }
            if let Some(base) = baseline_max {
                cross = cross.max(base + descent_max);
            }
            if let Some(base) = last_baseline_max {
                cross = cross.max(base + last_descent_max);
            }
        }
        if !row && !logical_row {
            for &p in line {
                let i = items[p];
                let align = b.children[i]
                    .styles
                    .align_self
                    .unwrap_or(b.styles.align_items);
                let child_cross =
                    b.children[i].width + b.children[i].margin.horizontal();
                if align == Align::Baseline {
                    baseline_cross_max = baseline_cross_max.max(child_cross);
                } else if align == Align::LastBaseline {
                    last_baseline_cross_max =
                        last_baseline_cross_max.max(child_cross);
                }
            }
        }
        line_baseline.push(baseline_max);
        line_descent.push(descent_max);
        line_last_baseline.push(last_baseline_max);
        line_last_descent.push(last_descent_max);
        line_baseline_cross.push(baseline_cross_max);
        line_last_baseline_cross.push(last_baseline_cross_max);
        line_cross.push(cross);
        line_main_used.push(used);
        line_sizes.push(
            line.iter()
                .enumerate()
                .map(|(k, &p)| {
                    clamp_main(&b.children[items[p]], b, sizes[k], row, content_w, pct_h_def, ctx)
                })
                .collect(),
        );
    }

    // Actual line main sizes from laid-out items (hypothetical
    // sizes can over/under-estimate content heights in a
    // column container; the container's auto main size and
    // reverse packing use the actual extent).
    let line_actual_used: Vec<f32> = lines
        .iter()
        .map(|line| {
            line.iter()
                .map(|&p| {
                    let c = &b.children[items[p]];
                    if row {
                        c.width + c.margin.horizontal()
                    } else {
                        c.height + c.margin.vertical()
                    }
                })
                .sum::<f32>()
                + main_gap * (line.len().saturating_sub(1)) as f32
        })
        .collect();
    // Cross-axis distribution of lines (align-content) when the
    // container cross size is definite and there are several lines,
    // or a single line that should stretch to the container.
    // A definite max-height clamps the line cross size of a
    // row container with auto height; stretch then targets
    // the clamped (definite) size.
    let cross_from_max = row
        && content_h_def.is_none()
        && max_h_def
            .map(|m| {
                line_cross.iter().sum::<f32>()
                    + cross_gap * (lines.len().saturating_sub(1)) as f32
                    > m
            })
            .unwrap_or(false);
    if cross_from_max {
        if lines.len() == 1 {
            line_cross[0] = max_h_def.unwrap();
        }
    }
    let total_cross: f32 =
        line_cross.iter().sum::<f32>() + cross_gap * (lines.len().saturating_sub(1)) as f32;
    let mut cross_offset = 0.0f32;
    let mut cross_extra_gap = 0.0f32;
    // Lines stack from the cross-start side; that side is the
    // physical cross-end when cross_start_is_end (writing-mode)
    // XOR wrap-reverse (which swaps cross-start/cross-end).
    // align-content flex-start/flex-end are relative to
    // cross-start; start/end are relative to the logical
    // start side, which wrap-reverse alone swaps away from
    // cross-start; left/right are physical (cross axis
    // horizontal only, else they behave as start).
    let wrap_reverse = b.styles.flex_wrap_reverse;
    let cross_reverse = cross_start_is_end ^ wrap_reverse;
    // Safe align-content: on overflow the lines align as if
    // start (logical start side), overflowing only past the
    // logical end. That also applies to a single line bigger
    // than the container.
    let align_content_safe_overflow = b.styles.align_content_safe
        && container_cross.map(|cc| total_cross > cc).unwrap_or(false);
    if let Some(cc) = container_cross {
        if lines.len() == 1 && !b.styles.flex_wrap && !b.styles.flex_wrap_reverse {
            // Single-line container with definite cross size:
            // the line's cross size is the container's, even
            // when an item is taller (center/end alignment then
            // overflows past the cross-start side, and stretch
            // targets the container, not the tallest item).
            // An auto cross size instead fits the line.
            let cross_definite = if row {
                content_h_def.is_some()
            } else {
                b.styles.width.is_some()
                    || b.styles.max_width.is_some()
                    || b.styles.min_width.is_some()
            };
            if total_cross <= cc || cross_definite {
                line_cross[0] = cc;
            }
        } else if !align_content_safe_overflow {
            let align_content = match b.styles.align_content {
                Justify::FlexStart => Justify::Start,
                Justify::FlexEnd => Justify::End,
                Justify::Start if wrap_reverse => Justify::End,
                Justify::End if wrap_reverse => Justify::Start,
                // left/right are physical on a horizontal
                // cross axis; on a vertical cross axis they
                // behave as start/end when it is the inline
                // axis (logical column), else both as start.
                Justify::Left if !row => {
                    if cross_reverse { Justify::End } else { Justify::Start }
                }
                Justify::Right if !row => {
                    if cross_reverse { Justify::Start } else { Justify::End }
                }
                Justify::Left => {
                    if wrap_reverse { Justify::End } else { Justify::Start }
                }
                Justify::Right if !logical_row => {
                    if wrap_reverse { Justify::Start } else { Justify::End }
                }
                Justify::Right => {
                    if wrap_reverse { Justify::End } else { Justify::Start }
                }
                other => other,
            };
            if align_content == Justify::Stretch && cc > total_cross {
                // align-content: normal/stretch (the default):
                // free cross space grows every line equally.
                let grow = (cc - total_cross) / lines.len() as f32;
                for lc in line_cross.iter_mut() {
                    *lc += grow;
                }
            } else if align_content != Justify::Stretch {
                let (off, extra) = distribute(align_content, cc - total_cross, lines.len());
                cross_offset = off;
                cross_extra_gap = extra;
            }
        }
    }
    // Physical cross position of each line. Lines advance
    // from cross-start; when that is the physical cross-end
    // the stack is mirrored within the container cross size
    // (overflowing toward the physical start if too big).
    let packed_cross = total_cross
        + cross_extra_gap * (lines.len().saturating_sub(1)) as f32;
    let cross_extent = container_cross.unwrap_or(packed_cross);
    // Safe-overflow fallback packs flush with the logical
    // start side instead of cross-start.
    let mirror_cross = if align_content_safe_overflow {
        cross_start_is_end
    } else {
        cross_reverse
    };
    let mut line_cross_pos: Vec<f32> = Vec::new();
    {
        let mut pos = cross_offset;
        for li in 0..lines.len() {
            if mirror_cross {
                line_cross_pos.push(
                    cross_extent - cross_offset - (pos - cross_offset)
                        - line_cross[li],
                );
            } else {
                line_cross_pos.push(pos);
            }
            pos += line_cross[li] + cross_gap + cross_extra_gap;
        }
    }

    // justify-content relative to main-start: flex-start/end
    // are main-start/end; start/end are the logical start/end
    // sides (swapped by row-reverse/column-reverse); left/
    // right are physical (main axis horizontal only, else
    // they behave as start).
    let direction_reverse = matches!(
        b.styles.flex_direction,
        FlexDirection::RowReverse | FlexDirection::ColumnReverse
    );
    let justify = match b.styles.justify_content {
        Justify::FlexStart => Justify::Start,
        Justify::FlexEnd => Justify::End,
        Justify::Start if direction_reverse => Justify::End,
        Justify::End if direction_reverse => Justify::Start,
        // left/right are physical on a horizontal main
        // axis. On a vertical main axis they behave as
        // start/end when it is the inline axis (logical
        // row container), and both as start when it is the
        // block axis (logical column container).
        Justify::Left if row => {
            if reverse { Justify::End } else { Justify::Start }
        }
        Justify::Right if row => {
            if reverse { Justify::Start } else { Justify::End }
        }
        Justify::Left => {
            if direction_reverse { Justify::End } else { Justify::Start }
        }
        Justify::Right if logical_row => {
            if direction_reverse { Justify::Start } else { Justify::End }
        }
        Justify::Right => {
            if direction_reverse { Justify::End } else { Justify::Start }
        }
        other => other,
    };
    // Place items.
    for (li, line) in lines.iter().enumerate() {
        let used = line_actual_used[li];
        // Free-space distribution basis: definite main size,
        // else the tallest actual line (auto main size fits
        // it, even when wrapping was against a max size).
        let effective_main = if row {
            container_main
        } else if content_h_def.is_some() {
            container_main
        } else {
            line_actual_used
                .iter()
                .copied()
                .fold(0.0, f32::max)
                .max(min_h_def.unwrap_or(0.0))
        };
        // Safe justify-content: on overflow align as logical
        // start, overflowing only past the logical end.
        let justify = if b.styles.justify_content_safe
            && effective_main.is_finite()
            && used > effective_main
        {
            if direction_reverse { Justify::End } else { Justify::Start }
        } else {
            justify
        };
        let (mut main_pos, extra_gap) = if effective_main.is_finite() {
            distribute(justify, effective_main - used, line.len())
        } else {
            (0.0, 0.0)
        };
        // Auto margins absorb free space on the main axis.
        let auto_count = line
            .iter()
            .map(|&p| {
                let c = &b.children[items[p]];
                if row {
                    (c.margin_auto_left as usize) + (c.margin_auto_right as usize)
                } else {
                    (c.margin_auto_top as usize) + (c.margin_auto_bottom as usize)
                }
            })
            .sum::<usize>();
        let auto_share = if auto_count > 0 && effective_main.is_finite() {
            main_pos = 0.0;
            (effective_main - used).max(0.0) / auto_count as f32
        } else {
            0.0
        };
        let extra_gap = if auto_count > 0 { 0.0 } else { extra_gap };
        for (k, &p) in line.iter().enumerate() {
            let i = items[p];
            let align = resolve_flex_align(
                &b.children[i],
                b.children[i].styles.align_self.unwrap_or(b.styles.align_items),
                row,
                cross_reverse,
                cross_start_is_end,
                logical_row,
            );
            let align_safe = if b.children[i].styles.align_self.is_some() {
                b.children[i].styles.align_self_safe
            } else {
                b.styles.align_items_safe
            };
            // Stretch on the cross axis (row flex): re-layout with
            // forced height when the item has no specified height.
            // (Stretch wins over the preferred aspect ratio here:
            // an img with definite width still stretches to the
            // line cross size.)
            if row
                && align == Align::Stretch
                && b.children[i].styles.height.is_none()
                && !b.children[i].margin_auto_top
                && !b.children[i].margin_auto_bottom
            {
                let target = clamp_explicit_height(
                    &b.children[i],
                    (line_cross[li] - b.children[i].margin.vertical()).max(0.0),
                    pct_h_def,
                    b.children[i].width,
                    ctx,
                );
                // Re-layout even when the size already matches if
                // a descendant resolves a percentage height/top
                // against this item: only the forced height makes
                // that basis definite. But only when the line's
                // cross size is itself definite (container height
                // definite, or another item in the line has a
                // definite height) — a line sized by this item's
                // own content does not make percentage heights
                // definite (they behave as auto).
                let line_cross_definite = (content_h_def.is_some() && !height_indefinite)
                    || min_h_def.is_some()
                    || cross_from_max
                    || line.iter().any(|&p| {
                        subtree_has_definite_min_height(&b.children[items[p]], 0)
                    })
                    || line.iter().any(|&p| {
                        let other = &b.children[items[p]];
                        other.styles.height.as_ref()
                            .map(|h| !h.contains('%') && sizing_keyword(h).is_none())
                            .unwrap_or(false)
                    });
                if (target - b.children[i].height).abs() > 0.5
                    || (line_cross_definite
                        && subtree_has_percent_height(&b.children[i]))
                {
                    let dims = Dimensions {
                        width: content_w,
                        height: pct_h_def,
                        forced_width: Some(b.children[i].width),
                        forced_height: Some(target),
                        shrink: true,
                        indefinite_height: !line_cross_definite,
                        pct_max_only: pct_max_only,
                    };
                    let child = &mut b.children[i];
                    calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + content_y), &[]);
                }
            }
            if !row
                && align == Align::Stretch
                && b.children[i].styles.width.is_none()
                && !b.children[i].margin_auto_left
                && !b.children[i].margin_auto_right
            {
                let aspect_definite_h = intrinsic_ratio(&b.children[i], ctx).is_some()
                    && flex_main_size_definite(&b.children[i], container_main);
                if !aspect_definite_h {
                    let target = clamp_explicit_width(
                        &b.children[i],
                        (line_cross[li] - b.children[i].margin.horizontal()).max(0.0),
                        Some(content_w),
                        ctx,
                    );
                    let main_size = line_sizes[li][k];
                    if (target - b.children[i].width).abs() > 0.5
                        || (main_size - b.children[i].height).abs() > 0.5
                    {
                        let basis_main = pct_h_def.unwrap_or(f32::INFINITY);
                        let main_definite = !main_from_max
                            && (flex_main_definite(
                                &b.children[i], false, basis_main, content_w, pct_h_def, ctx,
                            ) || (content_h_def.is_some() && !height_indefinite)
                                || (min_h_def.is_some() && container_main.is_finite()));
                        let dims = Dimensions {
                            width: content_w,
                            height: pct_h_def,
                            forced_width: Some(target),
                            forced_height: Some(main_size),
                            shrink: true,
                            indefinite_height: !main_definite,
                    pct_max_only: pct_max_only,
                        };
                        let child = &mut b.children[i];
                        calculate_layout(
                            child,
                            &dims,
                            ctx,
                            abs_cb,
                            (abs_pos.0 + content_x, abs_pos.1 + content_y),
                            &[],
                        );
                    }
                }
            }
            // Column item with auto cross size and non-stretch
            // alignment is fit-content sized into its line's
            // cross size, which may differ from the container
            // cross size it was first measured against (a
            // wider sibling can grow the line). Its resolved
            // main size stays frozen.
            if !row
                && align != Align::Stretch
                && b.children[i].styles.width.is_none()
                && intrinsic_ratio(&b.children[i], ctx).is_none()
                && !matches!(b.children[i].tag.as_str(), "img" | "canvas" | "video" | "iframe" | "svg")
                && !b.children[i].margin_auto_left
                && !b.children[i].margin_auto_right
                && (line_cross[li] > content_w + 0.5
                    || b.children[i].width > line_cross[li] + 0.5)
            {
                let dims = Dimensions {
                    width: line_cross[li],
                    height: content_h_def,
                    forced_width: None,
                    forced_height: Some(b.children[i].height),
                    shrink: true,
                    indefinite_height: false,
                    pct_max_only: false,
                };
                let child = &mut b.children[i];
                calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + content_y), &[]);
            }
            let child = &mut b.children[i];
            if row {
                // In reverse, main-start is the physical right:
                // margin-right (and its auto share) comes first.
                let auto_start = if reverse {
                    child.margin_auto_right
                } else {
                    child.margin_auto_left
                };
                let auto_end = if reverse {
                    child.margin_auto_left
                } else {
                    child.margin_auto_right
                };
                if auto_start {
                    main_pos += auto_share;
                }
                let mut x = content_x + main_pos + child.margin.left;
                if reverse {
                    x = content_x + content_w
                        - (main_pos + child.margin.right + child.width);
                }
                child.x = x;
                let child_cross = child.height + child.margin.vertical();
                // Cross auto margins absorb the line's free
                // cross space and override alignment.
                let cross_off = if child.margin_auto_top || child.margin_auto_bottom {
                    let free = (line_cross[li] - child_cross).max(0.0);
                    match (child.margin_auto_top, child.margin_auto_bottom) {
                        (true, true) => free / 2.0,
                        (true, false) => free,
                        _ => 0.0,
                    }
                } else if align_safe && child_cross > line_cross[li] {
                    // Safe alignment: overflow past the logical
                    // end only, flush with logical start.
                    if cross_start_is_end {
                        line_cross[li] - child_cross
                    } else {
                        0.0
                    }
                } else {
                    match align {
                        Align::Center => (line_cross[li] - child_cross) / 2.0,
                        Align::End => line_cross[li] - child_cross,
                        Align::Baseline => line_baseline[li]
                            .map(|max_base| {
                                let anchor = if wrap_reverse {
                                    line_cross[li] - line_descent[li]
                                } else {
                                    max_base
                                };
                                anchor - flex_item_baseline(child, ctx)
                            })
                            .unwrap_or(0.0),
                        // Stretch with a definite cross size
                        // falls back to the cross-start side
                        // (bottom when cross-start is the
                        // physical end, e.g. direction:rtl in
                        // a vertical container, or wrap-reverse).
                        Align::Stretch if cross_reverse => {
                            line_cross[li] - child_cross
                        }
                        // Last-baseline group flushes against
                        // the cross-end side (the mirror of
                        // the first-baseline group at
                        // cross-start).
                        Align::LastBaseline => line_last_baseline[li]
                            .map(|max_base| {
                                let anchor = if wrap_reverse {
                                    max_base
                                } else {
                                    line_cross[li] - line_last_descent[li]
                                };
                                anchor - flex_item_baseline_kind(child, ctx, true)
                            })
                            .unwrap_or(0.0),
                        _ => 0.0,
                    }
                };
                child.y = content_y + line_cross_pos[li] + cross_off + child.margin.top;
                shift_escaping_abspos(child, child.x - content_x, child.y - content_y);
                main_pos += child.width + child.margin.horizontal() + main_gap + extra_gap;
                if auto_end {
                    main_pos += auto_share;
                }
            } else {
                // Main auto margins, as in the row branch:
                // in reverse, margin-bottom comes first.
                let auto_start = if reverse {
                    child.margin_auto_bottom
                } else {
                    child.margin_auto_top
                };
                let auto_end = if reverse {
                    child.margin_auto_top
                } else {
                    child.margin_auto_bottom
                };
                if auto_start {
                    main_pos += auto_share;
                }
                let mut y = content_y + main_pos + child.margin.top;
                if reverse {
                    // Mirror within the container's final main
                    // size: definite height, else the tallest
                    // line (auto height fits it, so a shorter
                    // reverse line packs against the bottom).
                    let extent = content_h_def.unwrap_or_else(|| {
                        line_actual_used.iter().copied().fold(0.0, f32::max)
                    });
                    y = content_y + extent
                        - (main_pos + child.margin.bottom + child.height);
                }
                child.y = y;
                let child_cross = child.width + child.margin.horizontal();
                let cross_off = if child.margin_auto_left || child.margin_auto_right {
                    let free = (line_cross[li] - child_cross).max(0.0);
                    match (child.margin_auto_left, child.margin_auto_right) {
                        (true, true) => free / 2.0,
                        (true, false) => free,
                        _ => 0.0,
                    }
                } else if align_safe && child_cross > line_cross[li] {
                    if cross_start_is_end {
                        line_cross[li] - child_cross
                    } else {
                        0.0
                    }
                } else {
                    match align {
                        Align::Center => (line_cross[li] - child_cross) / 2.0,
                        Align::End => line_cross[li] - child_cross,
                        Align::Stretch if cross_reverse => {
                            line_cross[li] - child_cross
                        }
                        // Baseline alignment in a logical
                        // column container: first-baseline
                        // items align their left margin edges
                        // as a group flush with cross-start
                        // (widest item determines the group
                        // position); last-baseline items align
                        // their right margin edges flush with
                        // cross-end.
                        Align::Baseline if !logical_row => {
                            if cross_reverse {
                                line_cross[li] - line_baseline_cross[li]
                            } else {
                                0.0
                            }
                        }
                        Align::LastBaseline if !logical_row => {
                            if cross_reverse {
                                line_last_baseline_cross[li] - child_cross
                            } else {
                                line_cross[li] - child_cross
                            }
                        }
                        // Baseline alignment on a horizontal
                        // cross axis (logical row container):
                        // first-baseline group flush with
                        // cross-start, last-baseline group
                        // flush with cross-end. Bases are
                        // measured from the logical cross-start
                        // edge; wrap-reverse flips the physical
                        // cross-start side.
                        Align::Baseline | Align::LastBaseline => {
                            let last = align == Align::LastBaseline;
                            let group = if last {
                                line_last_baseline[li]
                            } else {
                                line_baseline[li]
                            };
                            group
                                .map(|max_base| {
                                    let base_logical = flex_item_baseline_cross(
                                        child, cross_start_is_end, last, ctx,
                                    );
                                    let base_phys = if wrap_reverse {
                                        child_cross - base_logical
                                    } else {
                                        base_logical
                                    };
                                    let anchor_phys = if last {
                                        if wrap_reverse {
                                            line_cross[li] - max_base
                                        } else {
                                            line_cross[li] - line_last_descent[li]
                                        }
                                    } else if wrap_reverse {
                                        line_descent[li]
                                    } else {
                                        max_base
                                    };
                                    if cross_reverse {
                                        line_cross[li] - anchor_phys
                                            - child_cross + base_phys
                                    } else {
                                        anchor_phys - base_phys
                                    }
                                })
                                .unwrap_or(0.0)
                        }
                        _ => 0.0,
                    }
                };
                child.x = content_x + line_cross_pos[li] + cross_off + child.margin.left;
                shift_escaping_abspos(child, child.x - content_x, child.y - content_y);
                main_pos += child.height + child.margin.vertical() + main_gap + extra_gap;
                if auto_end {
                    main_pos += auto_share;
                }
            }
        }
    }

    // The container's own baselines (for inline-level
    // placement of an inline-flex box): first line's baseline
    // group if it has baseline-aligned items, else the first
    // item's baseline; likewise the last line / last item.
    if row && !lines.is_empty() {
        // First/last line in cross-axis order: wrap-reverse
        // puts the first flex line at the cross-end.
        let first = if cross_reverse { lines.len() - 1 } else { 0 };
        b.flex_baseline = if let Some(base) = line_baseline[first] {
            let anchor = if wrap_reverse {
                line_cross[first] - line_descent[first]
            } else {
                base
            };
            Some(content_y + line_cross_pos[first] + anchor)
        } else {
            lines[first].first().and_then(|&p| {
                let child = &b.children[items[p]];
                first_baseline(child, ctx).map(|base| child.y + base)
            })
        };
        let last = if cross_reverse { 0 } else { lines.len() - 1 };
        b.flex_last_baseline = if let Some(base) = line_last_baseline[last] {
            let anchor = if wrap_reverse {
                base
            } else {
                line_cross[last] - line_last_descent[last]
            };
            Some(content_y + line_cross_pos[last] + anchor)
        } else if let Some(base) = line_baseline[last] {
            // No last-baseline group: a baseline-aligned last
            // line still establishes the container baseline
            // from that group when it is also the first line;
            // otherwise fall through to the last item.
            if last == first {
                let anchor = if wrap_reverse {
                    line_cross[last] - line_descent[last]
                } else {
                    base
                };
                Some(content_y + line_cross_pos[last] + anchor)
            } else {
                lines[last].last().and_then(|&p| {
                    let child = &b.children[items[p]];
                    last_baseline(child, ctx).map(|base| child.y + base)
                })
            }
        } else {
            lines[last].last().and_then(|&p| {
                let child = &b.children[items[p]];
                last_baseline(child, ctx).map(|base| child.y + base)
            })
        };
    } else if !items.is_empty() {
        // Physical column container: the container baseline
        // comes from the first item in visual order (lines
        // in cross-axis order, items in main-axis visual
        // order); likewise the last baseline from the last
        // item in visual order.
        let mut visual: Vec<usize> = Vec::new();
        let line_order: Vec<usize> = if cross_reverse {
            (0..lines.len()).rev().collect()
        } else {
            (0..lines.len()).collect()
        };
        for li in line_order {
            if reverse {
                visual.extend(lines[li].iter().rev().map(|&p| items[p]));
            } else {
                visual.extend(lines[li].iter().map(|&p| items[p]));
            }
        }
        // Baseline-aligned items in a logical column
        // container do not participate in baseline
        // alignment, so they get no preference here: the
        // first/last item in visual order establishes the
        // container baseline.
        let first_idx = visual[0];
        let first_child = &b.children[first_idx];
        b.flex_baseline = Some(
            first_baseline(first_child, ctx)
                .map(|base| first_child.y + base)
                .unwrap_or(first_child.y + first_child.height + first_child.margin.bottom),
        );
        let last_idx = *visual.last().unwrap();
        let last_child = &b.children[last_idx];
        b.flex_last_baseline = Some(
            last_baseline(last_child, ctx)
                .map(|base| last_child.y + base)
                .unwrap_or(last_child.y + last_child.height + last_child.margin.bottom),
        );
    }

    if row {
        let mut h = total_cross.max(container_cross.unwrap_or(0.0).min(total_cross));
        if let Some(m) = min_h_def {
            h = h.max(m);
        }
        if let Some(m) = max_h_def {
            h = h.min(m);
        }
        h
    } else if let Some(ch) = content_h_def {
        ch
    } else {
        let mut h = line_actual_used.iter().copied().fold(0.0, f32::max);
        if pct_col_gap_wrap {
            // The used inline size was determined before the
            // percentage gap resolved; wrapping does not
            // shrink it.
            h = h.max(inline_used);
        }
        if let Some(m) = min_h_def {
            h = h.max(m);
        }
        if let Some(m) = max_h_def {
            h = h.min(m);
        }
        h
    }
    // Note: when wrapping against max-height with auto height,
    // the used height is the tallest column, capped later by
    // clamp_height.
}

fn main_margins(child: &LayoutBox, row: bool, ctx: &Ctx) -> f32 {
    main_margins_basis(child, row, 0.0, ctx)
}

/// Percentage margins resolve against the containing block's
/// inline size on both axes, so flex main-axis margin sums
/// need the container content width as their basis.
fn main_margins_basis(child: &LayoutBox, row: bool, basis: f32, ctx: &Ctx) -> f32 {
    let fs = child.styles.font_size;
    let side = |i: usize| eval(&child.styles.margin[i], basis, fs, ctx).unwrap_or(0.0);
    if row {
        side(3) + side(1)
    } else {
        side(0) + side(2)
    }
}

/// Whether a column flex item's main size is definite for
/// percentage-height descendants: definite flex-basis, or
/// basis auto with a definite height. A percentage basis
/// against an indefinite container behaves as content and is
/// not definite.
fn flex_main_size_definite(child: &LayoutBox, container_main: f32) -> bool {
    match &child.styles.flex_basis {
        Some(raw) => {
            let low = raw.trim().to_ascii_lowercase();
            if low == "auto" {
                child
                    .styles
                    .height
                    .as_ref()
                    .map(|h| sizing_keyword(h).is_none() && !h.contains('%'))
                    .unwrap_or(false)
            } else if low == "content" || sizing_keyword(raw).is_some() {
                false
            } else if raw.contains('%') {
                container_main.is_finite()
            } else {
                true
            }
        }
        None => child
            .styles
            .height
            .as_ref()
            .map(|h| sizing_keyword(h).is_none() && !h.contains('%'))
            .unwrap_or(false),
    }
}


/// Content main size of a flex item (flex-basis:content and
/// the automatic size when basis/width/height are auto):
/// specified main size ignored, min/max main size not applied
/// (hypothetical size clamps later). A ratio-only replaced
/// item stretches into the available main size.
fn flex_content_main(
    child: &LayoutBox,
    container: &LayoutBox,
    row: bool,
    transferred_cross: bool,
    container_main: f32,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    if row {
        if child.tag == "svg" && ratio_only_replaced(child, ctx) && child.styles.width.is_none() {
            if let Some(h) = definite_height_value(child, content_h_def, ctx) {
                if let Some(w) = width_from_height(child, h, ctx) {
                    return w;
                }
            }
            if container_main.is_finite() {
                let mut w =
                    (container_main - margin_estimate_basis(child, content_w, ctx)).max(0.0);
                // Transferred min/max-height clamps the
                // stretched width through the ratio.
                if let Some(max_h) = definite_minmax_value(
                    &child.styles.max_height, content_h_def,
                    extras_estimate_h_basis(child, content_w, ctx),
                    child.styles.box_sizing_border, child, ctx,
                ) {
                    if let Some(tw) = width_from_height(child, max_h, ctx) {
                        w = w.min(tw);
                    }
                }
                if let Some(min_h) = definite_minmax_value(
                    &child.styles.min_height, content_h_def,
                    extras_estimate_h_basis(child, content_w, ctx),
                    child.styles.box_sizing_border, child, ctx,
                ) {
                    if let Some(tw) = width_from_height(child, min_h, ctx) {
                        w = w.max(tw);
                    }
                }
                return w;
            }
        }
        let align = resolve_align(
            child,
            child.styles.align_self.unwrap_or(container.styles.align_items),
            true,
        );
        let forced_h = if align == Align::Stretch && child.styles.height.is_none() {
            content_h_def.map(|h| (h - margin_estimate_v_basis(child, content_w, ctx)).max(0.0))
        } else {
            None
        };
        natural_width_content_raw(child, content_h_def, forced_h, ctx)
    } else {
        let cross_w = flex_item_cross_width(child, container, Some(content_w), ctx);
        if is_replaced(child) && child.children.is_empty() && child.text.is_none() {
            // Transfer through the ratio only when the cross
            // size actually determines the width (definite
            // width, ratio-only stretch, or cross size at
            // least the intrinsic width); a stretched-down
            // replaced box keeps its intrinsic height.
            let intrinsic_w = natural_width_content_raw(child, content_h_def, None, ctx);
            let align = resolve_align(
                child,
                child.styles.align_self.unwrap_or(container.styles.align_items),
                false,
            );
            if definite_width_value(child, Some(content_w), ctx).is_some()
                || ratio_only_replaced(child, ctx)
                // Cross size clamped away from the intrinsic
                // width by min/max-width transfers through the
                // ratio (transferred max-width, img-column-014).
                || (cross_w - intrinsic_w).abs() > 0.5
                || (align == Align::Stretch && (transferred_cross || cross_w <= intrinsic_w + 0.5))
            {
                if let Some(h) = height_from_width(child, cross_w, ctx) {
                    return h;
                }
            }
            let intrinsic_h = if let Some(img) = &child.image {
                img_intrinsic_height(img)
            } else if child.tag == "svg" {
                svg_intrinsic(child, ctx).1
            } else if child.control.is_some() {
                control_content_height(child, ctx)
            } else {
                child.attr("height").and_then(|h| h.parse().ok())
                    .unwrap_or(150.0)
            };
            return intrinsic_h + extras_estimate_h_basis(child, content_w, ctx);
        }
        natural_height_at_width(child, cross_w, ctx)
    }
}

/// Intrinsic keyword main size. fit-content/stretch limits
/// are margin-box sizes in flex-basis / min / max context:
/// the border box is the limit minus main-axis margins.
fn flex_keyword_main(
    child: &LayoutBox,
    container: &LayoutBox,
    row: bool,
    kw: &SizingKw,
    container_main: f32,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    let margins = if row {
        margin_estimate_basis(child, content_w, ctx)
    } else {
        margin_estimate_v_basis(child, content_w, ctx)
    };
    let limit_val = |limit: &Option<String>| -> Option<f32> {
        match limit {
            Some(l) => {
                let basis = if l.contains('%') {
                    if container_main.is_finite() {
                        container_main
                    } else if row {
                        content_w
                    } else {
                        content_h_def.unwrap_or(0.0)
                    }
                } else if row {
                    content_w
                } else {
                    content_h_def.unwrap_or(0.0)
                };
                eval(l, basis, child.styles.font_size, ctx)
            }
            None => None,
        }
    };
    if row {
        // A stretched item's keyword main size is measured at
        // its stretched cross size (column-wrap container
        // wrapping against the definite container height).
        let align = resolve_align(
            child,
            child.styles.align_self.unwrap_or(container.styles.align_items),
            true,
        );
        let forced_h = if align == Align::Stretch && child.styles.height.is_none() {
            content_h_def.map(|h| (h - margin_estimate_v_basis(child, content_w, ctx)).max(0.0))
        } else {
            None
        };
        let max_c = natural_width_content_raw(child, content_h_def, forced_h, ctx);
        let min_c = min_content_width_raw(child, content_h_def, forced_h, ctx);
        match kw {
            SizingKw::MinContent => min_c,
            SizingKw::MaxContent => max_c,
            SizingKw::FitContent(limit) => {
                let lim = limit_val(limit)
                    .map(|v| v - margins)
                    .unwrap_or_else(|| {
                        if container_main.is_finite() {
                            container_main - margins
                        } else {
                            max_c
                        }
                    });
                max_c.min(min_c.max(lim))
            }
            SizingKw::Stretch(limit) => {
                let lim = limit_val(limit).unwrap_or_else(|| {
                    if container_main.is_finite() {
                        container_main
                    } else {
                        content_w
                    }
                });
                (lim - margins).max(0.0)
            }
        }
    } else {
        let content_h = flex_content_main(
            child, container, false,
            matches!(kw, SizingKw::MinContent),
            container_main, content_w, content_h_def, ctx,
        );
        match kw {
            // Block-axis min/max-content are both the content
            // height at the used cross width.
            SizingKw::MinContent | SizingKw::MaxContent => content_h,
            SizingKw::FitContent(limit) => {
                let lim = limit_val(limit).map(|v| v - margins);
                match lim {
                    Some(l) => content_h.min(l.max(extras_estimate_h_basis(child, content_w, ctx))),
                    None => content_h,
                }
            }
            SizingKw::Stretch(limit) => {
                let lim = limit_val(limit).or(content_h_def);
                match lim {
                    Some(v) => (v - margins).max(0.0),
                    None => content_h,
                }
            }
        }
    }
}

fn flex_basis_size(
    child: &LayoutBox,
    container: &LayoutBox,
    row: bool,
    container_main: f32,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    if let Some(raw) = &child.styles.flex_basis {
        let low = raw.trim().to_ascii_lowercase();
        if low == "content" {
            return flex_content_main(
                child, container, row, false, container_main, content_w, content_h_def, ctx,
            );
        }
        if let Some(kw) = sizing_keyword(raw) {
            return flex_keyword_main(
                child, container, row, &kw, container_main, content_w, content_h_def, ctx,
            );
        }
        if low != "auto" {
            // Percentage basis against an indefinite container
            // main size behaves as content (specified main
            // size ignored).
            if raw.contains('%') && !container_main.is_finite() {
                return flex_content_main(
                    child, container, row, false, container_main, content_w, content_h_def, ctx,
                );
            }
            let basis = if container_main.is_finite() { container_main } else { content_w };
            if let Some(v) = eval(raw, basis, child.styles.font_size, ctx) {
                let pad = if row {
                    extras_estimate_w_basis(child, content_w, ctx)
                } else {
                    extras_estimate_h_basis(child, content_w, ctx)
                };
                let mut base = if child.styles.box_sizing_border { v } else { v + pad };
                if !row && is_table_box(child) {
                    // A table item's flex-basis sizes the grid
                    // box (like height); captions sit outside
                    // it, so the wrapper base size adds them.
                    for cap in child.children.iter().filter(|c| is_table_caption(c)) {
                        base += natural_height(cap, content_w, ctx);
                    }
                }
                return base;
            }
        }
    }
    // flex-basis: auto -> specified main size, else content.
    // The base size is not clamped by min/max main size.
    if row {
        if let Some(w) = definite_width_value(child, Some(content_w), ctx) {
            return w;
        }
        if let Some(kw) = child.styles.width.as_ref().and_then(|x| sizing_keyword(x)) {
            return flex_keyword_main(
                child, container, true, &kw, container_main, content_w, content_h_def, ctx,
            );
        }
        flex_content_main(child, container, true, false, container_main, content_w, content_h_def, ctx)
    } else {
        if let Some(h) = definite_height_value_inline(child, content_h_def, content_w, ctx) {
            return h;
        }
        if let Some(kw) = child.styles.height.as_ref().and_then(|x| sizing_keyword(x)) {
            return flex_keyword_main(
                child, container, false, &kw, container_main, content_w, content_h_def, ctx,
            );
        }
        flex_content_main(child, container, false, false, container_main, content_w, content_h_def, ctx)
    }
}

/// Whether the item's main size is definite for percentage
/// descendants: definite flex-basis, or basis auto with a
/// definite specified main size. Basis content / keyword /
/// indefinite percentage basis are not definite.
fn flex_main_definite(
    child: &LayoutBox,
    row: bool,
    container_main: f32,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> bool {
    if let Some(raw) = &child.styles.flex_basis {
        let low = raw.trim().to_ascii_lowercase();
        if low == "content" || sizing_keyword(raw).is_some() {
            return false;
        }
        if low != "auto" {
            return !(raw.contains('%') && !container_main.is_finite());
        }
    }
    if row {
        definite_width_value(child, Some(content_w), ctx).is_some()
    } else {
        definite_height_value(child, content_h_def, ctx).is_some()
    }
}

/// Explicit min main size (length/percentage/keyword), border-box.
fn flex_main_min_explicit(
    child: &LayoutBox,
    container: &LayoutBox,
    row: bool,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> Option<f32> {
    let raw = if row { &child.styles.min_width } else { &child.styles.min_height };
    let raw = raw.as_ref()?;
    if let Some(kw) = sizing_keyword(raw) {
        // Block-axis intrinsic min sizes behave as auto on a
        // flex item: the automatic minimum size, with its
        // specified-size suggestion cap (min-height:min-content
        // img floors at the transferred content size, not the
        // content height at its ratio-derived cross width).
        if !row && !matches!(kw, SizingKw::Stretch(_)) {
            return None;
        }
        let container_main = if row { content_w } else { content_h_def.unwrap_or(f32::INFINITY) };
        return Some(flex_keyword_main(
            child, container, row, &kw, container_main, content_w, content_h_def, ctx,
        ));
    }
    let basis = if row { Some(content_w) } else { content_h_def };
    if raw.contains('%') && basis.is_none() {
        return Some(0.0);
    }
    let v = eval(raw, basis.unwrap_or(0.0), child.styles.font_size, ctx)?;
    Some(if child.styles.box_sizing_border {
        v
    } else if row {
        v + extras_estimate_w_basis(child, content_w, ctx)
    } else {
        v + extras_estimate_h_basis(child, content_w, ctx)
    })
}

fn flex_main_max_explicit(
    child: &LayoutBox,
    container: &LayoutBox,
    row: bool,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> Option<f32> {
    let raw = if row { &child.styles.max_width } else { &child.styles.max_height };
    let raw = raw.as_ref()?;
    if raw.trim().eq_ignore_ascii_case("none") {
        return None;
    }
    if let Some(kw) = sizing_keyword(raw) {
        let container_main = if row { content_w } else { content_h_def.unwrap_or(f32::INFINITY) };
        return Some(flex_keyword_main(
            child, container, row, &kw, container_main, content_w, content_h_def, ctx,
        ));
    }
    let basis = if row { Some(content_w) } else { content_h_def };
    if raw.contains('%') && basis.is_none() {
        return None;
    }
    let v = eval(raw, basis.unwrap_or(0.0), child.styles.font_size, ctx)?;
    Some(if child.styles.box_sizing_border {
        v
    } else if row {
        v + extras_estimate_w_basis(child, content_w, ctx)
    } else {
        v + extras_estimate_h_basis(child, content_w, ctx)
    })
}

/// Automatic minimum size of a flex item (min-width/height: auto):
/// the content-based minimum, capped by the specified size
/// suggestion and any definite max size. Zero when the item's
/// computed overflow in the main axis is not visible (a
/// non-visible cross axis makes a visible main axis compute
/// to auto, and vice versa).
fn flex_automatic_min(
    child: &LayoutBox,
    container: &LayoutBox,
    row: bool,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    let visible = |o: Overflow| matches!(o, Overflow::Visible | Overflow::Clip);
    if !visible(child.styles.overflow_x) || !visible(child.styles.overflow_y) {
        return 0.0;
    }
    // Specified size suggestion: a definite main-size
    // property caps the content-based minimum, whatever the
    // flex-basis (flex-minimum-height-flex-items-030: basis
    // 0px with height:70px floors at 70, not at content).
    let suggestion = if row {
        definite_width_value(child, Some(content_w), ctx)
    } else {
        definite_height_value_inline(child, content_h_def, content_w, ctx)
    };
    let mut content_min = if row {
        let align = resolve_align(
            child,
            child.styles.align_self.unwrap_or(container.styles.align_items),
            true,
        );
        let forced_h = if align == Align::Stretch && child.styles.height.is_none() {
            content_h_def.map(|h| (h - margin_estimate_v_basis(child, content_w, ctx)).max(0.0))
        } else {
            None
        };
        let mut raw = min_content_width_raw(child, content_h_def, forced_h, ctx);
        // A percentage width/max-width on a replaced item is
        // resolvable against the definite container width for
        // automatic minimum sizing (its zero min-content
        // contribution only applies to intrinsic sizing).
        if is_replaced(child) {
            if child.styles.width.as_ref().map(|x| x.contains('%')).unwrap_or(false) {
                if let Some(dw) = definite_width_value(child, Some(content_w), ctx) {
                    raw = raw.max(dw);
                }
            } else if child.styles.max_width.as_ref().map(|x| x.contains('%')).unwrap_or(false) {
                if let Some(mw) = definite_minmax_value(
                    &child.styles.max_width, Some(content_w),
                    extras_estimate_w_basis(child, content_w, ctx),
                    child.styles.box_sizing_border, child, ctx,
                ) {
                    raw = raw.max(natural_width_content_raw(child, content_h_def, forced_h, ctx).min(mw));
                }
            }
        }
        // Transferred size from a definite cross size: exact
        // for a replaced box, a floor for aspect-ratio boxes.
        let cross_h = definite_height_value_inline(child, content_h_def, content_w, ctx)
            .or(forced_h)
            .map(|h| clamp_explicit_height(child, h, content_h_def, content_w, ctx));
        match cross_h.and_then(|h| width_from_height(child, h, ctx)) {
            Some(w) if is_replaced(child) => w,
            Some(w) => raw.max(w),
            None => raw,
        }
    } else {
        let mut cross_w = flex_item_cross_width(child, container, Some(content_w), ctx);
        if is_replaced(child) && child.children.is_empty() && child.text.is_none() {
            // The cross size is constrained by the container
            // and by min/max-width; the transferred height
            // comes from that constrained width.
            cross_w = cross_w.min(content_w);
            if let Some(min_w) = definite_minmax_value(
                &child.styles.min_width, Some(content_w),
                extras_estimate_w_basis(child, content_w, ctx),
                child.styles.box_sizing_border, child, ctx,
            ) {
                cross_w = cross_w.max(min_w);
            }
            match height_from_width(child, cross_w, ctx) {
                Some(h) => h,
                None => natural_height_at_width(child, cross_w, ctx),
            }
        } else {
            natural_height_at_width(child, cross_w, ctx)
        }
    };
    if child.box_type == BoxType::Table && row {
        content_min = content_min.max(
            table_min_width(child, ctx) + extras_estimate_w_basis(child, content_w, ctx),
        );
    }
    let mut floor = content_min;
    if child.box_type != BoxType::Table {
        if let Some(s) = suggestion {
            floor = floor.min(s);
        }
        if let Some(m) = flex_main_max_explicit(child, container, row, content_w, content_h_def, ctx) {
            floor = floor.min(m);
        }
    }
    floor.max(0.0)
}

/// Floor for a flex item's main size: explicit min, else the
/// automatic minimum. A table item's floor is at least its
/// min-content width.
fn flex_main_floor(
    child: &LayoutBox,
    container: &LayoutBox,
    row: bool,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    let mut floor = match flex_main_min_explicit(child, container, row, content_w, content_h_def, ctx) {
        Some(v) => v.max(0.0),
        None => flex_automatic_min(child, container, row, content_w, content_h_def, ctx),
    };
    if child.box_type == BoxType::Table && row {
        floor = floor.max(
            table_min_width(child, ctx) + extras_estimate_w_basis(child, content_w, ctx),
        );
    }
    floor
}

fn edge_estimate_v(raw: &[String; 4], b: &LayoutBox, ctx: &Ctx) -> f32 {
    let basis = b.pct_inline_basis.unwrap_or(0.0);
    let t = eval(&raw[0], basis, b.styles.font_size, ctx).unwrap_or(0.0);
    let bot = eval(&raw[2], basis, b.styles.font_size, ctx).unwrap_or(0.0);
    (t + bot).max(0.0)
}

/// Clamp a flex item main size by explicit min/max main size
/// (keyword values resolved against the real content; min
/// wins over max) and a table item's min-content floor.
fn clamp_main(
    child: &LayoutBox,
    container: &LayoutBox,
    size: f32,
    row: bool,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    let mut v = size;
    if let Some(max) = flex_main_max_explicit(child, container, row, content_w, content_h_def, ctx) {
        v = v.min(max);
    }
    if let Some(min) = flex_main_min_explicit(child, container, row, content_w, content_h_def, ctx) {
        v = v.max(min);
    }
    if child.box_type == BoxType::Table && row {
        v = v.max(table_min_width(child, ctx) + extras_estimate_w_basis(child, content_w, ctx));
    }
    v.max(0.0)
}

/// (start offset, extra gap between items) for justify/align-content.
fn distribute(kind: Justify, free: f32, count: usize) -> (f32, f32) {
    if count == 0 {
        return (0.0, 0.0);
    }
    if free <= 0.0 {
        // Overflow: end/center alignment overflows past the
        // start side; space distribution falls back to start
        // for flex items/lines. (The abspos static position
        // uses the CSS Align fallback instead: space-around/
        // evenly center — handled at that call site.)
        return match kind {
            Justify::End | Justify::FlexEnd | Justify::Right => (free, 0.0),
            Justify::Center => (free / 2.0, 0.0),
            _ => (0.0, 0.0),
        };
    }
    match kind {
        Justify::Start | Justify::FlexStart | Justify::Left | Justify::Stretch => (0.0, 0.0),
        Justify::End | Justify::FlexEnd | Justify::Right => (free, 0.0),
        Justify::Center => (free / 2.0, 0.0),
        Justify::SpaceBetween => {
            if count > 1 {
                (0.0, free / (count - 1) as f32)
            } else {
                (0.0, 0.0)
            }
        }
        Justify::SpaceAround => {
            let gap = free / count as f32;
            (gap / 2.0, gap)
        }
        Justify::SpaceEvenly => {
            let gap = free / (count + 1) as f32;
            (gap, gap)
        }
    }
}

/// Merge consecutive text atoms into a single anonymous flex/grid
/// item (words joined with spaces).
/// Pure-whitespace text sequences generate no anonymous
/// flex/grid item at all, even under white-space: pre
/// (flexbox 4) — remove them before split_text_children
/// turns their newlines into synthetic <br> atoms.
fn remove_pure_whitespace_text(b: &mut LayoutBox) {
    // CSS whitespace only: a non-breaking space is content
    // and does generate an anonymous item.
    b.children.retain(|c| {
        !(c.text.as_deref()
            .map(|t| t.chars().all(is_css_space))
            .unwrap_or(false))
    });
}

fn merge_text_items(b: &mut LayoutBox) {
    let mut out: Vec<LayoutBox> = Vec::with_capacity(b.children.len());
    for child in b.children.drain(..) {
        if child.box_type == BoxType::None {
            // display:none does not break a contiguous text run
            // (anonymous flex/grid item generation).
            continue;
        }
        if child.text.is_some() {
            if let Some(last) = out.last_mut() {
                if last.tag == "#text-item" {
                    if let Some(atom) = last.children.first_mut() {
                        let t = child.text.clone().unwrap();
                        let cur = atom.text.clone().unwrap_or_default();
                        atom.text = Some(if t == " " || cur.ends_with(' ') {
                            alloc::format!("{}{}", cur, t)
                        } else {
                            alloc::format!("{} {}", cur, t)
                        });
                        continue;
                    }
                }
            }
            let mut item_styles = child.styles.clone();
            sanitize_text_styles(&mut item_styles);
            item_styles.display = BoxType::Block;
            let mut item = LayoutBox::new("#text-item", BoxType::Block, item_styles, "");
            item.dom_path = child.dom_path.clone();
            item.is_link = child.is_link;
            // The text lives in a child atom so the anonymous
            // item lays out and paints exactly like a block
            // containing that text (word atoms, baselines).
            let mut atom_styles = child.styles.clone();
            sanitize_text_styles(&mut atom_styles);
            let mut atom = LayoutBox::new(&child.tag, BoxType::Inline, atom_styles, "");
            atom.dom_path = child.dom_path.clone();
            atom.is_link = child.is_link;
            atom.text = child.text.clone();
            item.children.push(atom);
            out.push(item);
        } else {
            out.push(child);
        }
    }
    // Anonymous items: leading/trailing collapsible whitespace
    // is removed (it does not make the item wider or shift its
    // text), and pure-whitespace items vanish entirely.
    for c in out.iter_mut() {
        if c.tag == "#text-item"
            && matches!(c.styles.white_space, WhiteSpace::Normal | WhiteSpace::Nowrap)
        {
            if let Some(atom) = c.children.first_mut() {
                if let Some(t) = &atom.text {
                    atom.text = Some(collapse_ws(t));
                }
            }
        }
    }
    // Pure-whitespace sequences generate no anonymous item
    // at all, even under white-space: pre (flexbox 4).
    out.retain(|c| {
        !(c.tag == "#text-item"
            && c.children
                .first()
                .and_then(|a| a.text.as_deref())
                .map(|t| t.chars().all(is_css_space))
                .unwrap_or(false))
    });
    b.children = out;
}

/// Natural height estimate (for column-flex hypothetical sizes and
/// table row measurement): lays out a clone? No — estimates from
/// content: text lines at the given width, block children stacked,
/// flex row = tallest item, etc.
fn natural_height(b: &LayoutBox, avail_width: f32, ctx: &Ctx) -> f32 {
    let h = natural_height_inner(b, avail_width, false, false, ctx);
    // Content-based height includes the horizontal scrollbar
    // gutter beside the content; a definite height already
    // includes it inside.
    if definite_height_value(b, None, ctx).is_some() {
        h
    } else {
        h + scrollbar_thickness(b).0
    }
}

/// Content height ignoring the box's own height property
/// (automatic minimum size in column flex).
fn natural_height_raw(b: &LayoutBox, avail_width: f32, ctx: &Ctx) -> f32 {
    natural_height_inner(b, avail_width, true, false, ctx) + scrollbar_thickness(b).0
}

/// Content height at a known used border-box width (flex
/// cross size), ignoring the height property. Unlike
/// natural_height_raw, avail_width is not the containing
/// width, so a percentage width does not resolve again.
fn natural_height_at_width(b: &LayoutBox, used_width: f32, ctx: &Ctx) -> f32 {
    natural_height_inner(b, used_width, true, true, ctx) + scrollbar_thickness(b).0
}

fn natural_height_inner(
    b: &LayoutBox,
    avail_width: f32,
    ignore_height: bool,
    avail_is_used: bool,
    ctx: &Ctx,
) -> f32 {
    if !ignore_height {
        if let Some(h) = definite_height_value(b, None, ctx) {
            return clamp_explicit_height(b, h, None, avail_width, ctx);
        }
    }
    // Used width estimate: definite width, else for a
    // replaced box its intrinsic width (avail_width is the
    // containing width, not the replaced box's width), else
    // fit-content for shrink-to-fit boxes, else avail_width
    // (block fill / flex cross size passed by the caller).
    let used_w = if avail_is_used {
        avail_width
    } else if let Some(dw) = definite_width_value(b, Some(avail_width), ctx) {
        dw
    } else if let Some(kw) = b.styles.width.as_ref().and_then(|x| sizing_keyword(x)) {
        match kw {
            SizingKw::MinContent => min_content_width_raw(b, None, None, ctx),
            SizingKw::MaxContent => natural_width_content_raw(b, None, None, ctx),
            SizingKw::FitContent(limit) => {
                let max_c = natural_width_content_raw(b, None, None, ctx);
                let min_c = min_content_width_raw(b, None, None, ctx);
                let lim = match &limit {
                    Some(l) => eval(l, avail_width, b.styles.font_size, ctx)
                        .map(|v| v - margin_estimate_basis(b, avail_width, ctx))
                        .unwrap_or(avail_width),
                    None => avail_width - margin_estimate_basis(b, avail_width, ctx),
                };
                max_c.min(min_c.max(lim))
            }
            SizingKw::Stretch(limit) => {
                let lim = match &limit {
                    Some(l) => eval(l, avail_width, b.styles.font_size, ctx).unwrap_or(avail_width),
                    None => avail_width,
                };
                (lim - margin_estimate_basis(b, avail_width, ctx)).max(0.0)
            }
        }
    } else if is_replaced(b) {
        natural_width_content_raw(b, None, None, ctx)
    } else if matches!(b.box_type, BoxType::InlineBlock | BoxType::InlineFlex | BoxType::InlineGrid)
        || b.styles.float != Float::None
        || b.is_out_of_flow()
    {
        let max_c = natural_width(b, ctx);
        let min_c = min_content_width(b, ctx);
        max_c.min(min_c.max(avail_width - margin_estimate_basis(b, avail_width, ctx)))
    } else {
        avail_width
    };
    let used_w = clamp_explicit_width(b, used_w, Some(avail_width), ctx);
    // Aspect transfer from the used width, with min/max-width
    // clamping already applied above.
    let mut ratio_h: Option<f32> = None;
    if ignore_height
        || b.styles.height.is_none()
        || b.styles.height.as_ref().map(|h| sizing_keyword(h).is_some()).unwrap_or(false)
    {
        if let Some(h) = height_from_width(b, used_w, ctx) {
            ratio_h = Some(h);
            if b.children.is_empty() && b.text.is_none() {
                return if ignore_height {
                    h
                } else {
                    clamp_explicit_height(b, h, None, used_w, ctx)
                };
            }
        }
    }
    // Percentage padding resolves against the containing
    // inline size; avail_width is that size in most calls
    // (column flex basis, block children), the used width
    // in others.
    let pad = extras_estimate_h_basis(b, avail_width, ctx);
    let content_w = (used_w - extras_estimate_w_basis(b, avail_width, ctx)).max(10.0);
    let content = if b.text.is_some() && b.styles.is_vertical() {
        // Inline size of vertical text is its advance.
        let text = b.text.as_deref().unwrap_or("");
        match b.styles.white_space {
            WhiteSpace::Pre | WhiteSpace::PreWrap => text
                .split('\n')
                .map(|line| text_width(b, line))
                .fold(0.0f32, f32::max),
            _ => text_width(b, &collapse_ws_preserve_edges(text)),
        }
    } else if let Some(text) = &b.text {
        let lh = b.styles.line_height(ctx);
        match b.styles.white_space {
            WhiteSpace::Pre | WhiteSpace::PreWrap => {
                text.split('\n').count() as f32 * lh
            }
            WhiteSpace::Nowrap => lh,
            _ => {
                // Greedy word wrap, like line breaking: a
                // word wider than the line overflows on its
                // own line instead of splitting by character
                // (unless break-word allows splitting it).
                let collapsed = collapse_ws(text);
                if b.styles.break_word {
                    let w = text_width(b, &collapsed);
                    let ratio = w / content_w;
                    let lines = (ratio as i32 as f32
                        + if ratio > ratio as i32 as f32 { 1.0 } else { 0.0 })
                    .max(1.0);
                    lines * lh
                } else {
                    let space_w = text_width(b, " ");
                    let mut lines = 1.0f32;
                    let mut line_w = 0.0f32;
                    for word in collapsed.split(' ').filter(|w| !w.is_empty()) {
                        let ww = text_width(b, word);
                        if line_w > 0.0 && line_w + space_w + ww > content_w + 0.5 {
                            lines += 1.0;
                            line_w = ww;
                        } else {
                            line_w += if line_w > 0.0 { space_w } else { 0.0 } + ww;
                        }
                    }
                    lines * lh
                }
            }
        }
    } else if b.image.is_some() {
        b.image.as_ref().map(|i| img_intrinsic_height(i)).unwrap_or(0.0)
    } else if b.control.is_some() {
        if b.tag == "button" && !b.children.is_empty() {
            b.children.iter().map(|c| natural_height(c, content_w, ctx)).fold(0.0, f32::max)
        } else {
            control_content_height(b, ctx)
        }
    } else if b.svg.is_some() {
        svg_intrinsic(b, ctx).1
    } else if b.children.is_empty() {
        0.0
    } else if is_math_tag(&b.tag) && !matches!(b.box_type, BoxType::Flex | BoxType::InlineFlex | BoxType::Grid | BoxType::InlineGrid) {
        match b.tag.as_str() {
            "mfrac" => {
                b.children.iter().map(|c| natural_height(c, content_w, ctx)).sum::<f32>() + 6.0
            }
            "mtable" => b
                .children
                .iter()
                .map(|r| r.children.iter().map(|c| natural_height(c, content_w, ctx)).fold(0.0, f32::max))
                .sum(),
            _ => b.children.iter().map(|c| natural_height(c, content_w, ctx)).fold(0.0, f32::max),
        }
    } else {
        match b.box_type {
            BoxType::Flex | BoxType::InlineFlex => {
                let items: Vec<&LayoutBox> =
                    b.children.iter().filter(|c| !c.is_out_of_flow() && !is_whitespace_text(c)).collect();
                let logical_row = matches!(b.styles.flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
                if logical_row != b.styles.is_vertical() {
                    if b.styles.flex_wrap && !b.styles.is_vertical() {
                        // Simulate lines at the available width.
                        let main_gap = gap_value(&b.styles.column_gap, b, content_w, ctx);
                        let cross_gap = gap_value(&b.styles.row_gap, b, 0.0, ctx);
                        let mut total = 0.0f32;
                        let mut line_w = 0.0f32;
                        let mut line_h = 0.0f32;
                        let mut line_items = 0usize;
                        // Baseline groups: line cross size
                        // must fit largest ascent + largest
                        // descent, not just tallest item.
                        let mut base_max: Option<f32> = None;
                        let mut desc_max = 0.0f32;
                        let mut last_base_max: Option<f32> = None;
                        let mut last_desc_max = 0.0f32;
                        for item in &items {
                            let iw = flex_item_width_contribution(item, b, None, false, ctx)
                                + margin_estimate(item, ctx);
                            let ih = flex_item_height_contribution(item, b, Some(iw), false, ctx)
                                + margin_estimate_v(item, ctx);
                            let added = if line_items == 0 { iw } else { iw + main_gap };
                            if line_items > 0 && line_w + added > content_w + 0.5 {
                                if let Some(bm) = base_max {
                                    line_h = line_h.max(bm + desc_max);
                                }
                                if let Some(bm) = last_base_max {
                                    line_h = line_h.max(bm + last_desc_max);
                                }
                                total += line_h + cross_gap;
                                line_w = iw;
                                line_h = ih;
                                line_items = 1;
                                base_max = None;
                                desc_max = 0.0;
                                last_base_max = None;
                                last_desc_max = 0.0;
                            } else {
                                line_w += added;
                                line_h = line_h.max(ih);
                                line_items += 1;
                            }
                            let align = item
                                .styles
                                .align_self
                                .unwrap_or(b.styles.align_items);
                            if (align == Align::Baseline
                                || align == Align::LastBaseline)
                                && item.styles.is_vertical()
                                    == b.styles.is_vertical()
                            {
                                let mt = eval(
                                    &item.styles.margin[0],
                                    0.0,
                                    item.styles.font_size,
                                    ctx,
                                )
                                .unwrap_or(0.0);
                                let found = if align == Align::LastBaseline {
                                    last_baseline(item, ctx)
                                } else {
                                    first_baseline(item, ctx)
                                };
                                let base = mt
                                    + item.border.top
                                    + item.padding.top
                                    + found.unwrap_or(ih);
                                if align == Align::LastBaseline {
                                    last_base_max = Some(
                                        last_base_max
                                            .map(|m: f32| m.max(base))
                                            .unwrap_or(base),
                                    );
                                    last_desc_max =
                                        last_desc_max.max(ih - base);
                                } else {
                                    base_max = Some(
                                        base_max
                                            .map(|m: f32| m.max(base))
                                            .unwrap_or(base),
                                    );
                                    desc_max = desc_max.max(ih - base);
                                }
                            }
                        }
                        if let Some(bm) = base_max {
                            line_h = line_h.max(bm + desc_max);
                        }
                        if let Some(bm) = last_base_max {
                            line_h = line_h.max(bm + last_desc_max);
                        }
                        total + line_h
                    } else {
                        let mut cross = 0.0f32;
                        let mut base_max: Option<f32> = None;
                        let mut desc_max = 0.0f32;
                        let mut last_base_max: Option<f32> = None;
                        let mut last_desc_max = 0.0f32;
                        for c in &items {
                            let ih = flex_item_height_contribution(
                                c, b, Some(content_w), false, ctx,
                            ) + margin_estimate_v(c, ctx);
                            cross = cross.max(ih);
                            let align = c
                                .styles
                                .align_self
                                .unwrap_or(b.styles.align_items);
                            if (align == Align::Baseline
                                || align == Align::LastBaseline)
                                && c.styles.is_vertical()
                                    == b.styles.is_vertical()
                            {
                                let mt = eval(
                                    &c.styles.margin[0],
                                    0.0,
                                    c.styles.font_size,
                                    ctx,
                                )
                                .unwrap_or(0.0);
                                let found = if align == Align::LastBaseline {
                                    last_baseline(c, ctx)
                                } else {
                                    first_baseline(c, ctx)
                                };
                                let base = mt
                                    + c.border.top
                                    + c.padding.top
                                    + found.unwrap_or(ih);
                                if align == Align::LastBaseline {
                                    last_base_max = Some(
                                        last_base_max
                                            .map(|m: f32| m.max(base))
                                            .unwrap_or(base),
                                    );
                                    last_desc_max =
                                        last_desc_max.max(ih - base);
                                } else {
                                    base_max = Some(
                                        base_max
                                            .map(|m: f32| m.max(base))
                                            .unwrap_or(base),
                                    );
                                    desc_max = desc_max.max(ih - base);
                                }
                            }
                        }
                        if let Some(bm) = base_max {
                            cross = cross.max(bm + desc_max);
                        }
                        if let Some(bm) = last_base_max {
                            cross = cross.max(bm + last_desc_max);
                        }
                        cross
                    }
                } else {
                    let gap = gap_value(
                        if logical_row { &b.styles.column_gap } else { &b.styles.row_gap },
                        b, 0.0, ctx,
                    );
                    let mut total = gap * (items.len().saturating_sub(1)) as f32;
                    for item in &items {
                        total += flex_item_height_contribution(item, b, Some(content_w), false, ctx)
                            + margin_estimate_v(item, ctx);
                    }
                    total
                }
            }
            _ if b.styles.is_vertical()
                && matches!(b.box_type, BoxType::Block | BoxType::InlineBlock) =>
            {
                // Inline size (height): longest block child or
                // unwrapped inline run.
                let mut extent = 0.0f32;
                let mut run_len = 0.0f32;
                for child in &b.children {
                    if child.is_out_of_flow() || child.box_type == BoxType::None {
                        continue;
                    }
                    if child.is_inline_level() {
                        if is_whitespace_text(child) {
                            continue;
                        }
                        if child.tag == "br" {
                            extent = extent.max(run_len);
                            run_len = 0.0;
                            continue;
                        }
                        run_len += natural_height(child, 0.0, ctx)
                            + margin_estimate_v(child, ctx);
                    } else {
                        extent = extent.max(run_len);
                        run_len = 0.0;
                        extent = extent.max(
                            natural_height(
                                child,
                                natural_width(child, ctx),
                                ctx,
                            ) + margin_estimate_v(child, ctx),
                        );
                    }
                }
                extent.max(run_len)
            }
            BoxType::Table | BoxType::InlineTable => {
                // Sum of row heights (rough).
                let mut total = 0.0;
                fn rows<'a>(b: &'a LayoutBox, out: &mut Vec<&'a LayoutBox>) {
                    for c in &b.children {
                        if c.tag == "tr" {
                            out.push(c);
                        } else if matches!(c.tag.as_str(), "thead" | "tbody" | "tfoot") {
                            rows(c, out);
                        }
                    }
                }
                let mut rs = Vec::new();
                rows(b, &mut rs);
                for r in rs {
                    total += r
                        .children
                        .iter()
                        .map(|c| natural_height(c, content_w, ctx))
                        .fold(0.0, f32::max);
                }
                total
            }
            _ => {
                let mut total = 0.0f32;
                let mut run_h = 0.0f32;
                let mut run_w = 0.0f32;
                let mut float_row_w = 0.0f32;
                let mut float_row_h = 0.0f32;
                for child in &b.children {
                    if child.is_out_of_flow() || child.box_type == BoxType::None {
                        continue;
                    }
                    if is_whitespace_text(child) {
                        continue;
                    }
                    if child.styles.float != Float::None {
                        // Contained floats pack side by side
                        // at the available width; a row's
                        // height is its tallest float.
                        let fw = natural_width(child, ctx)
                            + margin_estimate(child, ctx);
                        let fh = natural_height(child, content_w, ctx)
                            + margin_estimate_v(child, ctx);
                        if (child.styles.clear != "none"
                            && !child.styles.clear.is_empty())
                            || (float_row_w > 0.0
                                && float_row_w + fw > content_w + 0.5)
                        {
                            total += float_row_h;
                            float_row_w = 0.0;
                            float_row_h = 0.0;
                        }
                        float_row_w += fw;
                        float_row_h = float_row_h.max(fh);
                        continue;
                    }
                    if child.is_inline_level() {
                        let child_w = natural_width(child, ctx);
                        // The line box contains the container's
                        // strut, so a run of small atomic inlines
                        // is at least one line-height tall (as in
                        // layout_inline_run).
                        let child_h = natural_height(child, content_w, ctx)
                            .max(b.styles.line_height(ctx));
                        // Flush the current run only when this
                        // child wraps to a new line. A child
                        // wider than the line (e.g. a text atom
                        // whose natural height already accounts
                        // for wrapping at content_w) must not
                        // be counted twice.
                        if run_w > 0.0 && run_w + child_w > content_w + 0.5 {
                            total += run_h;
                            run_w = 0.0;
                            run_h = 0.0;
                        }
                        run_w += child_w;
                        run_h = run_h.max(child_h);
                    } else {
                        total += run_h + float_row_h;
                        run_h = 0.0;
                        run_w = 0.0;
                        float_row_w = 0.0;
                        float_row_h = 0.0;
                        total += natural_height(child, content_w, ctx)
                            + margin_estimate_v(child, ctx);
                    }
                }
                total + run_h + float_row_h
            }
        }
    };
    let mut h = content + pad;
    if let Some(rh) = ratio_h {
        h = h.max(rh);
    }
    if ignore_height {
        h
    } else {
        clamp_explicit_height(b, h, None, used_w, ctx)
    }
}

// ---------------------------------------------------------------------
// Grid layout (basic tracks)
// ---------------------------------------------------------------------

#[derive(Clone, Copy)]
enum TrackKind {
    Fixed(f32),
    Fr(f32),
    Auto,
}

/// A grid track: its sizing kind plus the minmax() minimum
/// as a floor (0 when the minimum is auto/content-based,
/// whose content floor the sizing code already applies).
#[derive(Clone, Copy)]
struct Track {
    kind: TrackKind,
    min: f32,
    /// repeat(auto-fit, ...): an empty track collapses to 0
    /// (unlike auto-fill, whose empty tracks keep their size).
    collapse_empty: bool,
}

impl Track {
    fn fixed(v: f32) -> Track {
        Track { kind: TrackKind::Fixed(v), min: 0.0, collapse_empty: false }
    }
    fn fr(f: f32) -> Track {
        Track { kind: TrackKind::Fr(f), min: 0.0, collapse_empty: false }
    }
    fn auto() -> Track {
        Track { kind: TrackKind::Auto, min: 0.0, collapse_empty: false }
    }
}

/// Parse a track list. `pct_base` is the grid container's
/// content size in this track list's axis, when definite:
/// percentage tracks resolve against it, and against an
/// indefinite size a percentage track behaves as auto
/// (CSS Grid 7.2.3) — it must not resolve against the
/// viewport or the other axis. A percentage minmax()
/// minimum against an indefinite size is 0.
fn grid_tracks(
    raw: Option<&str>,
    b: &LayoutBox,
    pct_base: Option<f32>,
    gap: f32,
    ctx: &Ctx,
) -> Vec<Track> {
    let Some(raw) = raw else { return Vec::new() };
    // One track-sizing function (not repeat/minmax).
    let single = |tok: &str| -> Track {
        let low = tok.trim().to_ascii_lowercase();
        if let Some(fr) = low.strip_suffix("fr") {
            if let Ok(f) = fr.parse::<f32>() {
                return Track::fr(f);
            }
        }
        if low == "auto" || low.contains("content") {
            return Track::auto();
        }
        if low.contains('%') && pct_base.is_none() {
            return Track::auto();
        }
        match eval(tok.trim(), pct_base.unwrap_or(0.0), b.styles.font_size, ctx) {
            Some(v) => Track::fixed(v),
            None => Track::auto(),
        }
    };
    let mut out = Vec::new();
    for tok in css::split_value_tokens(raw) {
        // Line names ([name]) name grid lines; they are not
        // tracks and must not create auto-sized ones.
        if tok.trim().starts_with('[') {
            continue;
        }
        let low = tok.to_ascii_lowercase();
        if let Some(inner) = low.strip_prefix("repeat(").and_then(|s| s.strip_suffix(')')) {
            let parts = css::split_top_level(inner, ',');
            if parts.len() >= 2 {
                let count = parts[0].trim();
                let auto_fit = count == "auto-fit";
                if auto_fit || count == "auto-fill" {
                    // repeat(auto-fill/auto-fit, <tracks>): as many
                    // repetitions as fit the container's definite
                    // size in this axis (at least one). The pattern
                    // needs a definite size per track (fixed, or a
                    // minmax() minimum); against an indefinite size
                    // or a content-sized pattern, one repetition.
                    let mut sub = grid_tracks(Some(&parts[1..].join(",")), b, pct_base, gap, ctx);
                    if auto_fit {
                        for t in &mut sub {
                            t.collapse_empty = true;
                        }
                    }
                    let pattern: Option<f32> = sub
                        .iter()
                        .map(|t| match t.kind {
                            TrackKind::Fixed(v) => Some(v),
                            _ if t.min > 0.0 => Some(t.min),
                            _ => None,
                        })
                        .sum::<Option<f32>>()
                        .map(|sum| sum + gap * (sub.len().saturating_sub(1)) as f32);
                    let reps = if sub.is_empty() {
                        0
                    } else {
                        match (pct_base, pattern) {
                        (Some(base), Some(pat)) if pat + gap > 0.0 => {
                            (((base + gap) / (pat + gap)) as usize).clamp(1, 64)
                        }
                        _ => 1,
                        }
                    };
                    for _ in 0..reps {
                        out.extend(sub.iter().copied());
                    }
                    continue;
                }
                if let Ok(n) = count.parse::<usize>() {
                    let sub = grid_tracks(Some(&parts[1..].join(",")), b, pct_base, gap, ctx);
                    for _ in 0..n.min(64) {
                        out.extend(sub.iter().copied());
                    }
                    continue;
                }
            }
        }
        if low.starts_with("minmax(") {
            // minmax(min, max): the maximum drives sizing
            // (fixed/fr/auto as before), the minimum is a
            // floor the track never shrinks below. A fixed
            // maximum below the minimum is ignored (the
            // minimum wins, CSS Grid 7.2.3).
            let inner = &tok[7..tok.len().saturating_sub(1)];
            let parts = css::split_top_level(inner, ',');
            if parts.len() >= 2 {
                let min_track = single(parts[0].trim());
                let min = match min_track.kind {
                    TrackKind::Fixed(v) => v,
                    _ => 0.0,
                };
                let mut track = single(parts[1].trim());
                track.min = min;
                if let TrackKind::Fixed(v) = track.kind {
                    if v < min {
                        track.kind = TrackKind::Fixed(min);
                    }
                }
                out.push(track);
                continue;
            }
        }
        out.push(single(&tok));
    }
    out
}

/// Explicit grid line start (grid-column: 2, grid-row: 1 / 3):
/// 0-based track index, negative lines count from the end of
/// the explicit grid. None for auto/span-only placement.
fn grid_line_start(raw: &Option<String>, n_tracks: usize) -> Option<usize> {
    let raw = raw.as_ref()?;
    let first = raw.split('/').next()?.trim().to_ascii_lowercase();
    if first == "auto" || first.starts_with("span") {
        return None;
    }
    let n: i32 = first.split_whitespace().next()?.parse().ok()?;
    if n > 0 {
        Some((n - 1) as usize)
    } else if n < 0 {
        Some((n_tracks as i32 + 1 + n).max(0) as usize)
    } else {
        None
    }
}

fn grid_span(raw: &Option<String>) -> usize {
    let Some(raw) = raw else { return 1 };
    let low = raw.to_ascii_lowercase();
    if let Some(pos) = low.find("span") {
        let rest = low[pos + 4..].trim();
        if let Ok(n) = rest.split_whitespace().next().unwrap_or("1").parse::<usize>() {
            return n.clamp(1, 32);
        }
    }
    if let Some((a, b)) = low.split_once('/') {
        if let (Ok(a), Ok(b)) = (a.trim().parse::<i32>(), b.trim().parse::<i32>()) {
            if b > a {
                return (b - a) as usize;
            }
        }
    }
    1
}

fn layout_grid(
    b: &mut LayoutBox,
    definite_height: Option<f32>,
    ctx: &Ctx,
    abs_cb: AbsCb,
    abs_pos: (f32, f32),
) -> f32 {
    remove_pure_whitespace_text(b);
    split_text_children(b);
    merge_text_items(b);
    for child in &mut b.children {
        // Grid items establish a BFC; float/clear don't apply.
        if !child.is_out_of_flow() && child.box_type != BoxType::None {
            child.styles.flow_root = true;
            child.styles.float = Float::None;
            child.styles.clear = String::new();
        }
    }
    let content_x = b.border.left + b.padding.left;
    let content_y = b.border.top + b.padding.top;
    let content_w = b.content_width;
    let content_h_def = definite_height.map(|h| (h - extras_h(b)).max(0.0));
    // Percentage gaps resolve against the used size in
    // their axis (column-gap: inline, row-gap: block).
    let vertical = b.styles.is_vertical();
    // column-gap is the inline-axis gap, row-gap the
    // block-axis gap; in vertical writing they swap physical
    // axes, as do the template track lists below.
    let col_gap = if vertical {
        gap_value(&b.styles.row_gap, b, content_w, ctx)
    } else {
        gap_value(&b.styles.column_gap, b, content_w, ctx)
    };
    let row_gap = if vertical {
        gap_value(&b.styles.column_gap, b, content_h_def.unwrap_or(0.0), ctx)
    } else {
        gap_value(&b.styles.row_gap, b, content_h_def.unwrap_or(0.0), ctx)
    };
    let mut items: Vec<usize> = (0..b.children.len())
        .filter(|&i| b.children[i].box_type != BoxType::None && !b.children[i].is_out_of_flow())
        .collect();
    items.sort_by_key(|&i| b.children[i].styles.order);
    if items.is_empty() {
        return 0.0;
    }
    // Percentage tracks resolve against the container's
    // content size in their own axis: template columns are
    // the inline axis, template rows the block axis (the
    // physical axes swap in vertical writing).
    let (inline_base, block_base) = if vertical {
        (content_h_def, Some(content_w))
    } else {
        (Some(content_w), content_h_def)
    };
    let logical_cols = grid_tracks(
        b.styles.grid_template_columns.as_deref(),
        b,
        inline_base,
        if vertical { row_gap } else { col_gap },
        ctx,
    );
    let logical_rows = grid_tracks(
        b.styles.grid_template_rows.as_deref(),
        b,
        block_base,
        if vertical { col_gap } else { row_gap },
        ctx,
    );
    // Implicit track sizing (grid-auto-columns/-rows): the
    // pattern cycles for successive implicit tracks. Physical
    // columns are the inline axis normally, the block axis in
    // vertical writing, and vice versa for physical rows.
    let auto_cols = grid_tracks(b.styles.grid_auto_columns.as_deref(), b, inline_base, col_gap, ctx);
    let auto_rows = grid_tracks(b.styles.grid_auto_rows.as_deref(), b, block_base, row_gap, ctx);
    let (implicit_col_tracks, implicit_row_tracks) = if vertical {
        (auto_rows, auto_cols)
    } else {
        (auto_cols, auto_rows)
    };
    let n_logical_cols = if logical_cols.is_empty() { 1 } else { logical_cols.len() };
    // Placement: logical row-major with column spans, then
    // transposed into physical tracks for vertical writing
    // (template rows are block-axis tracks, i.e. physical
    // columns; template columns are physical rows).
    let mut placement: Vec<(usize, usize, usize, usize)> = Vec::new(); // (pos, row, col, col_span)
    if vertical {
        let mut row = 0usize;
        let mut col = 0usize;
        for (pos, &i) in items.iter().enumerate() {
            let span = grid_span(&b.children[i].styles.grid_column).min(n_logical_cols);
            if col + span > n_logical_cols {
                row += 1;
                col = 0;
            }
            placement.push((pos, col, row, 1));
            col += span;
            if col >= n_logical_cols {
                col = 0;
                row += 1;
            }
        }
    } else {
        // Line-based placement with occupancy: items with a
        // definite row and column go exactly there (in any
        // document order); a definite column scans down for a
        // free cell, a definite row scans across, and auto
        // items flow row-major from the cursor skipping
        // occupied cells. Explicit columns beyond the template
        // create implicit columns (sized below).
        let mut occupied: Vec<Vec<bool>> = Vec::new();
        let cell_free = |occupied: &Vec<Vec<bool>>, r: usize, c: usize, span: usize| {
            (0..span).all(|k| !occupied.get(r).and_then(|row| row.get(c + k)).copied().unwrap_or(false))
        };
        let mark = |occupied: &mut Vec<Vec<bool>>, r: usize, c: usize, span: usize| {
            while occupied.len() <= r {
                occupied.push(Vec::new());
            }
            while occupied[r].len() < c + span {
                occupied[r].push(false);
            }
            for k in 0..span {
                occupied[r][c + k] = true;
            }
        };
        let starts: Vec<(Option<usize>, Option<usize>, usize)> = items
            .iter()
            .map(|&i| {
                (
                    grid_line_start(&b.children[i].styles.grid_row, logical_rows.len()),
                    grid_line_start(&b.children[i].styles.grid_column, n_logical_cols),
                    grid_span(&b.children[i].styles.grid_column),
                )
            })
            .collect();
        let mut placed: Vec<Option<(usize, usize, usize)>> = vec![None; items.len()];
        for (pos, &(r, c, span)) in starts.iter().enumerate() {
            if let (Some(r), Some(c)) = (r, c) {
                placed[pos] = Some((r, c, span));
                mark(&mut occupied, r, c, span);
            }
        }
        let (mut cur_r, mut cur_c) = (0usize, 0usize);
        for (pos, &(r, c, span0)) in starts.iter().enumerate() {
            if placed[pos].is_some() {
                continue;
            }
            let span = span0.min(n_logical_cols);
            let (pr, pc) = match (r, c) {
                (Some(r), None) => {
                    let mut c = 0usize;
                    while c + span <= n_logical_cols && !cell_free(&occupied, r, c, span) {
                        c += 1;
                    }
                    if c + span > n_logical_cols {
                        c = n_logical_cols - span;
                    }
                    (r, c)
                }
                (None, Some(c)) => {
                    let c = c.min(n_logical_cols - 1);
                    let span = span.min(n_logical_cols - c);
                    let mut r = 0usize;
                    while !cell_free(&occupied, r, c, span) {
                        r += 1;
                    }
                    (r, c)
                }
                _ => {
                    loop {
                        if cur_c + span > n_logical_cols {
                            cur_r += 1;
                            cur_c = 0;
                            continue;
                        }
                        if cell_free(&occupied, cur_r, cur_c, span) {
                            break;
                        }
                        cur_c += 1;
                    }
                    let at = (cur_r, cur_c);
                    cur_c += span;
                    if cur_c >= n_logical_cols {
                        cur_c = 0;
                        cur_r += 1;
                    }
                    at
                }
            };
            let span = if c.is_some() && r.is_none() {
                span.min(n_logical_cols - pc)
            } else {
                span
            };
            placed[pos] = Some((pr, pc, span));
            mark(&mut occupied, pr, pc, span);
        }
        for (pos, p) in placed.into_iter().enumerate() {
            let (r, c, span) = p.unwrap();
            placement.push((pos, r, c, span));
        }
    }
    let (mut tracks, row_tracks) = if vertical {
        (logical_rows, logical_cols)
    } else {
        (logical_cols, logical_rows)
    };
    if tracks.is_empty() {
        // No explicit columns: one implicit column, sized by
        // grid-auto-columns when given.
        tracks.push(implicit_col_tracks.first().copied().unwrap_or(Track::fr(1.0)));
    }
    // Explicit placement beyond the template creates implicit
    // columns, cycling through grid-auto-columns.
    let need_cols = placement.iter().map(|p| p.2 + p.3).max().unwrap_or(0);
    while tracks.len() < need_cols {
        let idx = tracks.len();
        tracks.push(
            implicit_col_tracks
                .get(idx % implicit_col_tracks.len().max(1))
                .copied()
                .unwrap_or(Track::auto()),
        );
    }
    let ncols = tracks.len();
    // Explicit tracks exist even when no item lands in them:
    // a 1fr 1fr row template in a definite-height grid sizes
    // the first row to half the height, item or no item.
    let nrows = (placement.iter().map(|p| p.1).max().unwrap_or(0) + 1)
        .max(row_tracks.len());
    // Column widths.
    let mut col_w: Vec<f32> = vec![0.0; ncols];
    let mut fr_total = 0.0f32;
    let mut fixed_total = col_gap * (ncols.saturating_sub(1)) as f32;
    for (ci, track) in tracks.iter().enumerate() {
        match track.kind {
            TrackKind::Fixed(v) => {
                col_w[ci] = v;
                fixed_total += v;
            }
            TrackKind::Fr(f) => fr_total += f,
            TrackKind::Auto => {
                let mut w = 0.0f32;
                for &(pos, _, c, _) in &placement {
                    if c == ci {
                        w = w.max(natural_width(&b.children[items[pos]], ctx));
                    }
                }
                col_w[ci] = w.max(track.min);
                fixed_total += col_w[ci];
            }
        }
    }
    if fr_total > 0.0 {
        let remaining = (content_w - fixed_total).max(0.0);
        for (ci, track) in tracks.iter().enumerate() {
            if let TrackKind::Fr(f) = track.kind {
                col_w[ci] = (remaining * f / fr_total).max(track.min);
            }
        }
    } else if content_w > fixed_total
        && matches!(b.styles.justify_content, Justify::Stretch | Justify::FlexStart)
    {
        // justify-content: normal stretches auto tracks to fill
        // a definite-size grid (an explicit distribution value
        // such as space-evenly leaves them at content size and
        // distributes the leftover instead, below).
        let autos: Vec<usize> = tracks.iter().enumerate()
            .filter(|(_, t)| matches!(t.kind, TrackKind::Auto))
            .map(|(i, _)| i)
            .collect();
        if !autos.is_empty() {
            let extra = (content_w - fixed_total) / autos.len() as f32;
            for ci in autos {
                col_w[ci] += extra;
            }
        }
    }
    // Empty repeat(auto-fit) columns collapse to zero width
    // (auto-fill columns keep theirs).
    for (ci, track) in tracks.iter().enumerate() {
        if track.collapse_empty && !placement.iter().any(|p| p.2 == ci) {
            col_w[ci] = 0.0;
        }
    }
    // Lay out items at cell width; row heights from tallest.
    let mut row_h: Vec<f32> = vec![0.0; nrows];
    for &(pos, r, c, span0) in &placement {
        let i = items[pos];
        let span = span0.min(ncols - c);
        let cell_w: f32 = col_w[c..c + span].iter().sum::<f32>()
            + col_gap * (span.saturating_sub(1)) as f32;
        let align = resolve_align(&b.children[i], b.children[i].styles.align_self.unwrap_or(b.styles.align_items), true);
        let forced_w = if b.children[i].styles.width.is_none() {
            // Stretch-fit: content box floors at zero, so the
            // border box never shrinks below padding+border
            // even when that overflows the grid area.
            Some(
                (cell_w - margin_estimate(&b.children[i], ctx))
                    .max(extras_estimate_w(&b.children[i], ctx)),
            )
        } else {
            None
        };
        let _ = align;
        let dims = Dimensions {
            width: cell_w,
            height: content_h_def,
            forced_width: forced_w,
            forced_height: None,
            shrink: true,
            indefinite_height: false,
                    pct_max_only: false,
        };
        let child = &mut b.children[i];
        child.x = content_x;
        child.y = content_y;
        calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + content_y), &[]);
        row_h[r] = row_h[r].max(child.height + child.margin.vertical());
    }
    // Effective row tracks: explicit template rows, then
    // implicit rows cycling through grid-auto-rows (auto when
    // unset). A fixed track is exactly its size — taller
    // content overflows it rather than growing it. An empty
    // repeat(auto-fit) track collapses to zero.
    let eff_row_tracks: Vec<Track> = (0..nrows)
        .map(|ri| {
            if ri < row_tracks.len() {
                row_tracks[ri]
            } else if !implicit_row_tracks.is_empty() {
                implicit_row_tracks[(ri - row_tracks.len()) % implicit_row_tracks.len()]
            } else {
                Track::auto()
            }
        })
        .collect();
    let row_has_item: Vec<bool> = (0..nrows)
        .map(|ri| placement.iter().any(|p| p.1 == ri))
        .collect();
    for (ri, track) in eff_row_tracks.iter().enumerate() {
        if track.collapse_empty && !row_has_item[ri] {
            row_h[ri] = 0.0;
            continue;
        }
        if let TrackKind::Fixed(v) = track.kind {
            row_h[ri] = v;
        }
        row_h[ri] = row_h[ri].max(track.min);
    }
    if let Some(ch) = content_h_def {
        // Implicit rows in a definite-height grid stretch to fill
        // it (align-content: normal/stretch). Without this a
        // chess/sudoku board (columns templated, rows implicit,
        // fixed square height) collapsed to content-height rows
        // at the top with blank space below.
        let has_fr_rows = eff_row_tracks.iter().any(|t| matches!(t.kind, TrackKind::Fr(_)));
        if !has_fr_rows && nrows > 0 && b.styles.align_content == Justify::Stretch {
            // Stretch auto/implicit rows (not fixed tracks).
            let stretchable: Vec<usize> = (0..nrows)
                .filter(|&i| {
                    matches!(eff_row_tracks[i].kind, TrackKind::Auto)
                        && !(eff_row_tracks[i].collapse_empty && !row_has_item[i])
                })
                .collect();
            let used: f32 = row_h.iter().sum::<f32>()
                + row_gap * (nrows.saturating_sub(1)) as f32;
            if ch > used && !stretchable.is_empty() {
                let extra = (ch - used) / stretchable.len() as f32;
                for i in stretchable { row_h[i] += extra; }
            }
        }
        let fr_rows: Vec<usize> = eff_row_tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| matches!(t.kind, TrackKind::Fr(_)))
            .map(|(i, _)| i)
            .filter(|&i| i < nrows)
            .collect();
        if !fr_rows.is_empty() {
            // Proper fr sizing: an fr track gets its share of the
            // space left by non-fr tracks, NOT content height plus
            // an equal slice of the leftover (that made empty chess
            // rows shorter than piece rows). Content height is the
            // track minimum (1fr = minmax(auto, 1fr)): tracks whose
            // minimum exceeds their share freeze at the minimum and
            // the rest re-split what remains.
            let gaps = row_gap * (nrows.saturating_sub(1)) as f32;
            let non_fr: f32 = (0..nrows)
                .filter(|i| !fr_rows.contains(i))
                .map(|i| row_h[i])
                .sum();
            let mut frozen: Vec<bool> = vec![false; nrows];
            loop {
                let frozen_h: f32 = fr_rows
                    .iter()
                    .filter(|&&i| frozen[i])
                    .map(|&i| row_h[i])
                    .sum();
                let fr_sum: f32 = fr_rows
                    .iter()
                    .filter(|&&i| !frozen[i])
                    .map(|&i| match eff_row_tracks[i].kind {
                        TrackKind::Fr(f) => f,
                        _ => 0.0,
                    })
                    .sum();
                if fr_sum <= 0.001 {
                    break;
                }
                let unit = ((ch - gaps - non_fr - frozen_h).max(0.0)) / fr_sum;
                let mut froze_any = false;
                for &i in &fr_rows {
                    if frozen[i] {
                        continue;
                    }
                    if let TrackKind::Fr(f) = eff_row_tracks[i].kind {
                        if row_h[i] > unit * f {
                            frozen[i] = true;
                            froze_any = true;
                        }
                    }
                }
                if !froze_any {
                    for &i in &fr_rows {
                        if !frozen[i] {
                            if let TrackKind::Fr(f) = eff_row_tracks[i].kind {
                                row_h[i] = unit * f;
                            }
                        }
                    }
                    break;
                }
            }
        }
    }
    // Place. Content distribution (justify-content inline,
    // align-content block; swapped in vertical writing)
    // spreads leftover space around/between tracks. Collapsed
    // repeat(auto-fit) tracks are ignored entirely, including
    // their gaps.
    let track_offsets = |sizes: &[f32],
                         collapsed: &[bool],
                         gap: f32,
                         container: Option<f32>,
                         dist: Justify,
                         start: f32|
     -> Vec<f32> {
        let live: Vec<usize> = (0..sizes.len()).filter(|&i| !collapsed[i]).collect();
        let used: f32 = live.iter().map(|&i| sizes[i]).sum::<f32>()
            + gap * (live.len().saturating_sub(1)) as f32;
        let leftover = container.map(|c| c - used).unwrap_or(0.0);
        let (mut lead, mut extra) = (0.0f32, 0.0f32);
        if leftover > 0.0 && !live.is_empty() {
            match dist {
                Justify::Center => lead = leftover / 2.0,
                Justify::End | Justify::FlexEnd | Justify::Right => lead = leftover,
                Justify::SpaceBetween if live.len() > 1 => {
                    extra = leftover / (live.len() - 1) as f32;
                }
                Justify::SpaceAround => {
                    extra = leftover / live.len() as f32;
                    lead = extra / 2.0;
                }
                Justify::SpaceEvenly => {
                    extra = leftover / (live.len() + 1) as f32;
                    lead = extra;
                }
                _ => {}
            }
        }
        let mut offsets = vec![start; sizes.len()];
        let mut acc = start + lead;
        for (n, &i) in live.iter().enumerate() {
            offsets[i] = acc;
            acc += sizes[i];
            if n + 1 < live.len() {
                acc += gap + extra;
            }
        }
        offsets
    };
    let col_collapsed: Vec<bool> = tracks
        .iter()
        .enumerate()
        .map(|(ci, t)| t.collapse_empty && !placement.iter().any(|p| p.2 == ci))
        .collect();
    let row_collapsed: Vec<bool> = eff_row_tracks
        .iter()
        .enumerate()
        .map(|(ri, t)| t.collapse_empty && !row_has_item[ri])
        .collect();
    let (dist_x, dist_y) = if vertical {
        (b.styles.align_content, b.styles.justify_content)
    } else {
        (b.styles.justify_content, b.styles.align_content)
    };
    let col_x = track_offsets(&col_w, &col_collapsed, col_gap, Some(content_w), dist_x, content_x);
    let row_y = track_offsets(&row_h, &row_collapsed, row_gap, content_h_def, dist_y, content_y);
    for &(pos, r, c, _) in &placement {
        let i = items[pos];
        // Stretch height to row if auto.
        if b.children[i].styles.height.is_none()
            && b.styles.align_items == Align::Stretch
            && (row_h[r] - b.children[i].margin.vertical() - b.children[i].height).abs() > 0.5
        {
            let dims = Dimensions {
                width: col_w[c],
                height: content_h_def,
                forced_width: Some(b.children[i].width),
                forced_height: Some((row_h[r] - b.children[i].margin.vertical()).max(extras_estimate_h(&b.children[i], ctx))),
                shrink: true,
                indefinite_height: false,
                    pct_max_only: false,
            };
            let child = &mut b.children[i];
            calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + content_y), &[]);
        }
        let child = &mut b.children[i];
        child.x = col_x[c] + child.margin.left;
        child.y = row_y[r] + child.margin.top;
        shift_escaping_abspos(child, child.x - content_x, child.y - content_y);
    }
    row_h.iter().sum::<f32>() + row_gap * (nrows.saturating_sub(1)) as f32
}

// ---------------------------------------------------------------------
// Table layout (colspan/rowspan, CSS column widths)
// ---------------------------------------------------------------------

fn table_rows(b: &LayoutBox) -> Vec<(Option<usize>, usize)> {
    let mut rows = Vec::new();
    for (i, child) in b.children.iter().enumerate() {
        if is_table_row(child) {
            rows.push((None, i));
        } else if is_table_section(child) {
            for (j, grand) in child.children.iter().enumerate() {
                if is_table_row(grand) {
                    rows.push((Some(i), j));
                }
            }
        }
    }
    rows
}

fn span_attr(b: &LayoutBox, name: &str) -> usize {
    b.attr(name)
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, 64)
}

// ---------------------------------------------------------------------
// Collapsing borders model (CSS2 17.6.2)
// ---------------------------------------------------------------------

#[derive(Clone, Copy)]
struct TablePlaced {
    section: Option<usize>,
    tr_idx: usize,
    cell_idx: usize,
    col: usize,
    colspan: usize,
    rowspan: usize,
}

/// Cell placement with rowspan occupancy, shared by layout and
/// intrinsic sizing.
fn table_placement(
    b: &LayoutBox,
    rows: &[(Option<usize>, usize)],
    ncols_hint: usize,
) -> (Vec<Vec<TablePlaced>>, usize) {
    let mut placed: Vec<Vec<TablePlaced>> = Vec::new();
    let mut occupied: Vec<Vec<bool>> = Vec::new();
    let mut ncols = ncols_hint;
    for (ri, (section, tr_idx)) in rows.iter().enumerate() {
        while occupied.len() <= ri {
            occupied.push(Vec::new());
        }
        let tr = match section {
            None => &b.children[*tr_idx],
            Some(s) => &b.children[*s].children[*tr_idx],
        };
        let mut row_placed: Vec<TablePlaced> = Vec::new();
        let mut col = 0usize;
        for (ci, cell) in tr.children.iter().enumerate() {
            if !is_table_cell(cell) {
                continue;
            }
            while occupied[ri].get(col).copied().unwrap_or(false) {
                col += 1;
            }
            let colspan = span_attr(cell, "colspan");
            let rowspan = span_attr(cell, "rowspan");
            for r in 0..rowspan {
                while occupied.len() <= ri + r {
                    occupied.push(Vec::new());
                }
                for c in 0..colspan {
                    while occupied[ri + r].len() <= col + c {
                        occupied[ri + r].push(false);
                    }
                    occupied[ri + r][col + c] = true;
                }
            }
            ncols = ncols.max(col + colspan);
            row_placed.push(TablePlaced {
                section: *section,
                tr_idx: *tr_idx,
                cell_idx: ci,
                col,
                colspan,
                rowspan,
            });
            col += colspan;
        }
        placed.push(row_placed);
    }
    (placed, ncols)
}

struct ColInfo {
    styles: LayoutStyles,
    group: Option<(usize, LayoutStyles)>,
    collapsed: bool,
}

fn table_cols(b: &LayoutBox) -> Vec<ColInfo> {
    let mut cols = Vec::new();
    let mut group_id = 0usize;
    for child in &b.children {
        if child.tag == "colgroup" {
            let group = (group_id, child.styles.clone());
            group_id += 1;
            let col_children: Vec<&LayoutBox> =
                child.children.iter().filter(|c| c.tag == "col").collect();
            if col_children.is_empty() {
                for _ in 0..span_attr(child, "span") {
                    cols.push(ColInfo {
                        styles: child.styles.clone(),
                        group: Some(group.clone()),
                        collapsed: child.styles.visibility_collapse,
                    });
                }
            } else {
                for col in col_children {
                    for _ in 0..span_attr(col, "span") {
                        cols.push(ColInfo {
                            styles: col.styles.clone(),
                            group: Some(group.clone()),
                            collapsed: col.styles.visibility_collapse
                                || child.styles.visibility_collapse,
                        });
                    }
                }
            }
        } else if child.tag == "col" {
            for _ in 0..span_attr(child, "span") {
                cols.push(ColInfo {
                    styles: child.styles.clone(),
                    group: None,
                    collapsed: child.styles.visibility_collapse,
                });
            }
        }
    }
    cols
}

/// The winning border on one grid edge segment.
#[derive(Clone)]
struct EdgeWin {
    width: f32,
    style: String,
    color: Option<Color>,
}

struct CollapsedGrid {
    /// win_v[row][edge 0..=ncols], win_h[edge 0..=nrows][col]
    win_v: Vec<Vec<EdgeWin>>,
    win_h: Vec<Vec<EdgeWin>>,
    left_half: f32,
    right_half: f32,
    top_half: f32,
    bottom_half: f32,
    collapsed_cols: Vec<bool>,
    collapsed_rows: Vec<bool>,
}

struct BorderCand {
    width: f32,
    style: String,
    color: Option<Color>,
    /// cell 5 > row 4 > row group 3 > column 2 > column
    /// group 1 > table 0 (CSS2 17.6.2.1 rule 4).
    origin: u8,
}

fn border_cand(
    styles: &LayoutStyles,
    side: usize,
    origin: u8,
    ctx: &Ctx,
    orig: Option<&([String; 4], [String; 4], [Option<Color>; 4])>,
) -> BorderCand {
    let (width_raw, style_raw, color) = match orig {
        Some((w, s, c)) => (&w[side], &s[side], c[side]),
        None => (
            &styles.border_width[side],
            &styles.border_style[side],
            styles.border_color[side],
        ),
    };
    let style = style_raw.trim().to_ascii_lowercase();
    let width = eval(width_raw, 0.0, styles.font_size, ctx).unwrap_or(0.0).max(0.0);
    let (width, style) = if style == "none" || style == "hidden" {
        (0.0, style)
    } else if width <= 0.0 {
        (0.0, String::from("none"))
    } else if style.is_empty() {
        (width, String::from("solid"))
    } else {
        (width, style)
    };
    BorderCand {
        width,
        style,
        color: color.or(styles.color),
        origin,
    }
}

fn resolve_edge(cands: Vec<BorderCand>) -> EdgeWin {
    // Rule 1: hidden wins over everything and suppresses the
    // border. Rule 2: wider wins. Rule 3: style precedence.
    // Rule 4: origin precedence. Ties keep the first candidate
    // (candidates are added top/left element first, rule 5).
    fn style_rank(style: &str) -> u8 {
        match style {
            "double" => 8,
            "solid" => 7,
            "dashed" => 6,
            "dotted" => 5,
            "ridge" => 4,
            "outset" => 3,
            "groove" => 2,
            "inset" => 1,
            _ => 0,
        }
    }
    let mut best: Option<BorderCand> = None;
    for cand in cands {
        if cand.style == "hidden" {
            return EdgeWin {
                width: 0.0,
                style: String::from("hidden"),
                color: None,
            };
        }
        let better = match &best {
            None => true,
            Some(b) => {
                (cand.width, style_rank(&cand.style), cand.origin)
                    > (b.width, style_rank(&b.style), b.origin)
            }
        };
        if better {
            best = Some(cand);
        }
    }
    match best {
        Some(c) => EdgeWin {
            width: c.width,
            style: c.style,
            color: c.color,
        },
        None => EdgeWin {
            width: 0.0,
            style: String::from("none"),
            color: None,
        },
    }
}

/// Resolve every grid edge of a border-collapse table.
fn collapsed_grid(
    b: &LayoutBox,
    rows: &[(Option<usize>, usize)],
    placed: &[Vec<TablePlaced>],
    ncols: usize,
    ctx: &Ctx,
) -> CollapsedGrid {
    let nrows = rows.len();
    let cols = table_cols(b);
    let mut collapsed_cols: Vec<bool> = (0..ncols)
        .map(|c| cols.get(c).map(|ci| ci.collapsed).unwrap_or(false))
        .collect();
    let mut collapsed_rows: Vec<bool> = Vec::new();
    for (section, tr_idx) in rows {
        let tr = match section {
            None => &b.children[*tr_idx],
            Some(s) => &b.children[*s].children[*tr_idx],
        };
        let section_collapsed = section
            .map(|s| b.children[s].styles.visibility_collapse)
            .unwrap_or(false);
        collapsed_rows.push(tr.styles.visibility_collapse || section_collapsed);
    }
    // A cell with visibility:collapse collapses its column.
    for row_placed in placed {
        for p in row_placed {
            let cell = get_cell(b, p.section, p.tr_idx, p.cell_idx);
            if cell.styles.visibility_collapse_specified {
                for c in p.col..(p.col + p.colspan).min(ncols) {
                    collapsed_cols[c] = true;
                }
            }
        }
    }
    let mut cand_v: Vec<Vec<Vec<BorderCand>>> =
        (0..nrows).map(|_| (0..=ncols).map(|_| Vec::new()).collect()).collect();
    let mut cand_h: Vec<Vec<Vec<BorderCand>>> =
        (0..=nrows).map(|_| (0..ncols).map(|_| Vec::new()).collect()).collect();
    // Cells (origin 5), top/left element first for ties.
    for (ri, row_placed) in placed.iter().enumerate() {
        for p in row_placed {
            let cell = get_cell(b, p.section, p.tr_idx, p.cell_idx);
            let orig = cell.collapsed_orig_border.as_ref();
            for r in ri..(ri + p.rowspan).min(nrows) {
                cand_v[r][p.col].push(border_cand(&cell.styles, 3, 5, ctx, orig));
                if p.col + p.colspan <= ncols {
                    cand_v[r][p.col + p.colspan]
                        .push(border_cand(&cell.styles, 1, 5, ctx, orig));
                }
            }
            for c in p.col..(p.col + p.colspan).min(ncols) {
                cand_h[ri][c].push(border_cand(&cell.styles, 0, 5, ctx, orig));
                if ri + p.rowspan <= nrows {
                    cand_h[ri + p.rowspan][c]
                        .push(border_cand(&cell.styles, 2, 5, ctx, orig));
                }
            }
        }
    }
    // Rows (4) and row groups (3).
    for (ri, (section, tr_idx)) in rows.iter().enumerate() {
        let tr = match section {
            None => &b.children[*tr_idx],
            Some(s) => &b.children[*s].children[*tr_idx],
        };
        for c in 0..ncols {
            cand_h[ri][c].push(border_cand(&tr.styles, 0, 4, ctx, None));
            cand_h[ri + 1][c].push(border_cand(&tr.styles, 2, 4, ctx, None));
        }
        cand_v[ri][0].push(border_cand(&tr.styles, 3, 4, ctx, None));
        cand_v[ri][ncols].push(border_cand(&tr.styles, 1, 4, ctx, None));
        if let Some(s) = section {
            let sec = &b.children[*s];
            let first = rows.iter().position(|(sec2, _)| *sec2 == Some(*s)) == Some(ri);
            let last = rows.iter().rposition(|(sec2, _)| *sec2 == Some(*s)) == Some(ri);
            if first {
                for c in 0..ncols {
                    cand_h[ri][c].push(border_cand(&sec.styles, 0, 3, ctx, None));
                }
            }
            if last {
                for c in 0..ncols {
                    cand_h[ri + 1][c].push(border_cand(&sec.styles, 2, 3, ctx, None));
                }
            }
            cand_v[ri][0].push(border_cand(&sec.styles, 3, 3, ctx, None));
            cand_v[ri][ncols].push(border_cand(&sec.styles, 1, 3,  ctx, None));
        }
    }
    // Columns (2) and column groups (1): vertical edges along
    // the column, horizontal only at the table's outer edges.
    for c in 0..ncols {
        let Some(col) = cols.get(c) else { continue };
        for r in 0..nrows {
            cand_v[r][c].push(border_cand(&col.styles, 3, 2, ctx, None));
            cand_v[r][c + 1].push(border_cand(&col.styles, 1, 2, ctx, None));
        }
        if nrows > 0 {
            cand_h[0][c].push(border_cand(&col.styles, 0, 2, ctx, None));
            cand_h[nrows][c].push(border_cand(&col.styles, 2, 2, ctx, None));
        }
        if let Some((gid, gstyles)) = &col.group {
            let group_start =
                c == 0 || cols[c - 1].group.as_ref().map(|g| g.0) != Some(*gid);
            let group_end = c + 1 >= ncols
                || cols.get(c + 1).and_then(|n| n.group.as_ref().map(|g| g.0))
                    != Some(*gid);
            for r in 0..nrows {
                if group_start {
                    cand_v[r][c].push(border_cand(gstyles, 3, 1, ctx, None));
                }
                if group_end {
                    cand_v[r][c + 1].push(border_cand(gstyles, 1, 1, ctx, None));
                }
            }
            if nrows > 0 {
                cand_h[0][c].push(border_cand(gstyles, 0, 1, ctx, None));
                cand_h[nrows][c].push(border_cand(gstyles, 2, 1, ctx, None));
            }
        }
    }
    // Table (0): outer edges only.
    for r in 0..nrows {
        cand_v[r][0].push(border_cand(&b.styles, 3, 0, ctx, None));
        cand_v[r][ncols].push(border_cand(&b.styles, 1, 0, ctx, None));
    }
    if nrows > 0 {
        for c in 0..ncols {
            cand_h[0][c].push(border_cand(&b.styles, 0, 0, ctx, None));
            cand_h[nrows][c].push(border_cand(&b.styles, 2, 0, ctx, None));
        }
    }
    let win_v: Vec<Vec<EdgeWin>> = cand_v
        .into_iter()
        .map(|row| row.into_iter().map(resolve_edge).collect())
        .collect();
    let win_h: Vec<Vec<EdgeWin>> = cand_h
        .into_iter()
        .map(|row| row.into_iter().map(resolve_edge).collect())
        .collect();
    let half = |w: f32| w / 2.0;
    CollapsedGrid {
        left_half: win_v.iter().map(|r| half(r[0].width)).fold(0.0, f32::max),
        right_half: win_v.iter().map(|r| half(r[ncols].width)).fold(0.0, f32::max),
        top_half: win_h.first().map(|r| r.iter().map(|e| half(e.width)).fold(0.0, f32::max)).unwrap_or(0.0),
        bottom_half: win_h.last().map(|r| r.iter().map(|e| half(e.width)).fold(0.0, f32::max)).unwrap_or(0.0),
        win_v,
        win_h,
        collapsed_cols,
        collapsed_rows,
    }
}

/// Half of the winning borders around a placed cell:
/// [top, right, bottom, left], the insets its content sees.
fn cell_half_borders(grid: &CollapsedGrid, ri: usize, p: &TablePlaced) -> [f32; 4] {
    let nrows = grid.win_v.len();
    let top = (p.col..p.col + p.colspan)
        .filter_map(|c| grid.win_h.get(ri).and_then(|r| r.get(c)))
        .map(|e| e.width / 2.0)
        .fold(0.0, f32::max);
    let bottom = (p.col..p.col + p.colspan)
        .filter_map(|c| grid.win_h.get(ri + p.rowspan).and_then(|r| r.get(c)))
        .map(|e| e.width / 2.0)
        .fold(0.0, f32::max);
    let left = (ri..(ri + p.rowspan).min(nrows))
        .filter_map(|r| grid.win_v[r].get(p.col))
        .map(|e| e.width / 2.0)
        .fold(0.0, f32::max);
    let right = (ri..(ri + p.rowspan).min(nrows))
        .filter_map(|r| grid.win_v[r].get(p.col + p.colspan))
        .map(|e| e.width / 2.0)
        .fold(0.0, f32::max);
    [top, right, bottom, left]
}

fn table_natural_width(b: &LayoutBox, ctx: &Ctx) -> f32 {
    let rows = table_rows(b);
    let mut col_w: Vec<f32> = Vec::new();
    // <col> width hints seed the columns (table-layout:fixed
    // takes its width from these; sheet.html sets 46px + 26x100px).
    for child in &b.children {
        let cols: Vec<&LayoutBox> = if child.tag == "colgroup" {
            child.children.iter().filter(|c| c.tag == "col").collect()
        } else if child.tag == "col" {
            vec![child]
        } else {
            Vec::new()
        };
        for col in cols {
            let span = span_attr(col, "span");
            let w = col
                .styles
                .width
                .as_ref()
                .and_then(|v| eval(v, 0.0, col.styles.font_size, ctx))
                .or_else(|| col.attr("width").and_then(|v| eval(&attr_length(v), 0.0, col.styles.font_size, ctx)))
                .unwrap_or(0.0);
            for _ in 0..span {
                col_w.push(w);
            }
        }
    }
    let hinted = col_w.len();
    let spacing0 = if b.styles.border_collapse { 0.0 } else { b.styles.border_spacing };
    // Collapsed borders: column widths carry half the winning
    // edge borders (not the cells' full specified borders),
    // collapsed columns contribute nothing, and the table
    // width includes the outer half-borders.
    let collapsed = if b.styles.border_collapse {
        let (placed, ncols) = table_placement(b, &rows, col_w.len());
        Some((placed, collapsed_grid(b, &rows, &table_placement(b, &rows, col_w.len()).0, ncols, ctx)))
    } else {
        None
    };
    if let Some((_, grid)) = &collapsed {
        for (c, w) in col_w.iter_mut().enumerate() {
            if grid.collapsed_cols.get(c).copied().unwrap_or(false) {
                *w = 0.0;
            }
        }
    }
    for (ri, (section, tr_idx)) in rows.iter().enumerate() {
        let tr = match section {
            None => &b.children[*tr_idx],
            Some(s) => &b.children[*s].children[*tr_idx],
        };
        let mut col = 0usize;
        for cell in tr.children.iter().filter(|c| is_table_cell(c)) {
            let span = span_attr(cell, "colspan");
            let mut w = match definite_width_value(cell, None, ctx) {
                Some(v) => ((v - spacing0 * (span - 1) as f32)
                    / span as f32).max(0.0),
                None => natural_width(cell, ctx) / span as f32,
            };
            if let Some((placed, grid)) = &collapsed {
                if let Some(p) = placed[ri].iter().find(|p| {
                    core::ptr::eq(get_cell(b, p.section, p.tr_idx, p.cell_idx), cell)
                }) {
                    let half = cell_half_borders(grid, ri, p);
                    let own = border_estimate(cell, [3, 1], ctx);
                    w = ((w * span as f32 - own + half[3] + half[1])
                        / span as f32).max(0.0);
                    if grid.collapsed_cols.get(p.col).copied().unwrap_or(false)
                        && span == 1
                    {
                        w = 0.0;
                    }
                }
            }
            for k in 0..span {
                if col + k >= col_w.len() {
                    col_w.push(w);
                } else if !(b.styles.table_layout_fixed && col + k < hinted && col_w[col + k] > 0.0) {
                    col_w[col + k] = col_w[col + k].max(w);
                }
            }
            col += span;
        }
    }
    let spacing = if b.styles.border_collapse { 0.0 } else { b.styles.border_spacing };
    let outer_halves = collapsed
        .as_ref()
        .map(|(_, g)| g.left_half + g.right_half)
        .unwrap_or(0.0);
    let grid = col_w.iter().sum::<f32>() + spacing * (col_w.len() + 1) as f32 + outer_halves;
    // A caption wider than the grid widens the table.
    let caption = b.children.iter()
        .filter(|c| is_table_caption(c))
        .map(|c| natural_width(c, ctx))
        .fold(0.0f32, f32::max);
    grid.max(caption)
}

fn table_min_width(b: &LayoutBox, ctx: &Ctx) -> f32 {
    let rows = table_rows(b);
    let mut col_w: Vec<f32> = Vec::new();
    let collapsed = if b.styles.border_collapse {
        let (placed, ncols) = table_placement(b, &rows, 0);
        let grid = collapsed_grid(b, &rows, &placed, ncols, ctx);
        Some((placed, grid))
    } else {
        None
    };
    for (ri, (section, tr_idx)) in rows.iter().enumerate() {
        let tr = match section {
            None => &b.children[*tr_idx],
            Some(s) => &b.children[*s].children[*tr_idx],
        };
        let mut col = 0usize;
        for cell in tr.children.iter().filter(|c| is_table_cell(c)) {
            let span = span_attr(cell, "colspan");
            let mut w = min_content_width_raw(cell, None, None, ctx) / span as f32;
            if let Some((placed, grid)) = &collapsed {
                if let Some(p) = placed[ri].iter().find(|p| {
                    core::ptr::eq(get_cell(b, p.section, p.tr_idx, p.cell_idx), cell)
                }) {
                    let half = cell_half_borders(grid, ri, p);
                    let own = border_estimate(cell, [3, 1], ctx);
                    w = ((w * span as f32 - own + half[3] + half[1])
                        / span as f32).max(0.0);
                    if grid.collapsed_cols.get(p.col).copied().unwrap_or(false)
                        && span == 1
                    {
                        w = 0.0;
                    }
                }
            }
            for k in 0..span {
                if col + k >= col_w.len() {
                    col_w.push(w);
                } else {
                    col_w[col + k] = col_w[col + k].max(w);
                }
            }
            col += span;
        }
    }
    let spacing = if b.styles.border_collapse { 0.0 } else { b.styles.border_spacing };
    let outer_halves = collapsed
        .as_ref()
        .map(|(_, g)| g.left_half + g.right_half)
        .unwrap_or(0.0);
    col_w.iter().sum::<f32>() + spacing * (col_w.len() + 1) as f32 + outer_halves
}

fn layout_table(
    b: &mut LayoutBox,
    definite_height: Option<f32>,
    ctx: &Ctx,
    abs_cb: AbsCb,
    abs_pos: (f32, f32),
) -> f32 {
    let content_x = b.border.left + b.padding.left;
    let mut content_y = b.border.top + b.padding.top;
    let content_w = b.content_width;
    let spacing = if b.styles.border_collapse { 0.0 } else { b.styles.border_spacing };
    // Captions above the grid (caption-side: bottom captions
    // are placed after the grid below). Caption margins
    // collapse with the table wrapper box, so they do not
    // offset the grid here.
    for i in 0..b.children.len() {
        if is_table_caption(&b.children[i]) && !b.children[i].styles.caption_bottom {
            let dims = Dimensions::child(content_w, None);
            let child = &mut b.children[i];
            child.x = content_x;
            child.y = content_y;
            calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + content_y), &[]);
            content_y += child.height;
        }
    }
    // Bottom captions: lay out now (height only; final y is
    // set after the grid) so a definite/forced height can
    // subtract them before distributing extra over rows.
    let mut bottom_captions_h = 0.0f32;
    for i in 0..b.children.len() {
        if is_table_caption(&b.children[i]) && b.children[i].styles.caption_bottom {
            let dims = Dimensions::child(content_w, None);
            let child = &mut b.children[i];
            child.x = content_x;
            child.y = content_y;
            calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + content_y), &[]);
            bottom_captions_h += child.height;
        }
    }
    let rows = table_rows(b);
    if rows.is_empty() {
        // No grid rows: the grid box still takes the definite
        // height (specified height sizes the grid, captions
        // outside it; a forced wrapper height leaves the
        // captions' share to them).
        let top_captions_h = content_y - (b.border.top + b.padding.top);
        let grid_h = match definite_height {
            Some(dh) if b.styles.height.is_some() => (dh - extras_h(b)).max(0.0),
            Some(dh) => (dh - extras_h(b) - top_captions_h - bottom_captions_h).max(0.0),
            None => 0.0,
        };
        let mut bottom_y = content_y + grid_h;
        for i in 0..b.children.len() {
            if is_table_caption(&b.children[i]) && b.children[i].styles.caption_bottom {
                let child = &mut b.children[i];
                child.x = content_x;
                let dy = bottom_y - child.y;
                child.y = bottom_y;
                shift_escaping_abspos(child, 0.0, dy);
                bottom_y += child.height;
            }
        }
        return bottom_y - (b.border.top + b.padding.top);
    }
    // Column width hints from <col> elements.
    let mut col_hints: Vec<Option<f32>> = Vec::new();
    for child in &b.children {
        if child.tag == "colgroup" {
            for col in &child.children {
                if col.tag == "col" {
                    let span = span_attr(col, "span");
                    let w = col
                        .styles
                        .width
                        .as_ref()
                        .and_then(|v| eval(v, content_w, col.styles.font_size, ctx))
                        .or_else(|| col.attr("width").and_then(|v| eval(&attr_length(v), content_w, col.styles.font_size, ctx)));
                    for _ in 0..span {
                        col_hints.push(w);
                    }
                }
            }
        } else if child.tag == "col" {
            let span = span_attr(child, "span");
            let w = child
                .styles
                .width
                .as_ref()
                .and_then(|v| eval(v, content_w, child.styles.font_size, ctx))
                .or_else(|| child.attr("width").and_then(|v| eval(&attr_length(v), content_w, child.styles.font_size, ctx)));
            for _ in 0..span {
                col_hints.push(w);
            }
        }
    }
    let (placed, ncols) = table_placement(b, &rows, col_hints.len());
    if ncols == 0 {
        b.collapsed_borders.clear();
        b.suppress_border_paint = false;
        return 0.0;
    }
    // Collapsing borders: resolve every grid edge, rewrite
    // each cell's border styles to the winning half-borders
    // (its content insets), and suppress the table-internal
    // boxes' own border painting in favour of the segments
    // built below. Collapsed tracks get zero size.
    let grid = if b.styles.border_collapse {
        let grid = collapsed_grid(b, &rows, &placed, ncols, ctx);
        b.suppress_border_paint = true;
        for child in b.children.iter_mut() {
            if is_table_row(child) || is_table_section(child)
                || matches!(child.tag.as_str(), "col" | "colgroup")
            {
                child.suppress_border_paint = true;
                for grand in child.children.iter_mut() {
                    if is_table_row(grand) {
                        grand.suppress_border_paint = true;
                    }
                }
            }
        }
        for (ri, row_placed) in placed.iter().enumerate() {
            for p in row_placed {
                let half = cell_half_borders(&grid, ri, p);
                let wins = [
                    grid.win_h[ri].get(p.col).cloned(),
                    grid.win_v[ri].get(p.col + p.colspan).cloned(),
                    grid.win_h.get(ri + p.rowspan).and_then(|r| r.get(p.col)).cloned(),
                    grid.win_v[ri].get(p.col).cloned(),
                ];
                let cell = get_cell_mut(b, p.section, p.tr_idx, p.cell_idx);
                if cell.collapsed_orig_border.is_none() {
                    cell.collapsed_orig_border = Some((
                        cell.styles.border_width.clone(),
                        cell.styles.border_style.clone(),
                        cell.styles.border_color,
                    ));
                }
                for side in 0..4 {
                    cell.styles.border_width[side] =
                        alloc::format!("{}px", half[side]);
                    if let Some(win) = &wins[side] {
                        cell.styles.border_style[side] = win.style.clone();
                        cell.styles.border_color[side] = win.color;
                    }
                }
                cell.suppress_border_paint = true;
                if grid.collapsed_rows.get(ri).copied().unwrap_or(false)
                    || grid.collapsed_cols.get(p.col).copied().unwrap_or(false)
                {
                    cell.styles.visibility_hidden = true;
                }
            }
        }
        Some(grid)
    } else {
        b.collapsed_borders.clear();
        None
    };
    // Column widths: specified (cell/col) > natural; then fit to
    // the table content width by distributing/shrinking.
    // Fixed layout with a definite table width: column widths
    // come only from <col> elements and first-row cells; cell
    // content never widens a column, and unspecified columns
    // share the remaining table width equally (CSS2 17.5.2.1).
    let fixed_definite = b.styles.table_layout_fixed && b.width_definite;
    let mut col_w: Vec<f32> = vec![0.0; ncols];
    let mut col_fixed: Vec<bool> = vec![false; ncols];
    for ci in 0..ncols {
        if let Some(Some(w)) = col_hints.get(ci) {
            col_w[ci] = *w;
            col_fixed[ci] = true;
        }
        if grid.as_ref().map(|g| g.collapsed_cols.get(ci).copied().unwrap_or(false)).unwrap_or(false) {
            col_w[ci] = 0.0;
            col_fixed[ci] = true;
        }
    }
    for (ri, row_placed) in placed.iter().enumerate() {
        for p in row_placed {
            if fixed_definite && ri > 0 {
                continue;
            }
            let cell = get_cell(b, p.section, p.tr_idx, p.cell_idx);
            if let Some(raw) = &cell.styles.width {
                if let Some(v) = eval(raw, content_w, cell.styles.font_size, ctx) {
                    let half_w = grid.as_ref().map(|g| {
                        let h = cell_half_borders(g, ri, p);
                        h[3] + h[1]
                    }).unwrap_or(0.0);
                    let w = if cell.styles.box_sizing_border {
                        v
                    } else {
                        v + edge_estimate(&cell.styles.padding, cell, ctx) + half_w
                    };
                    // The cell border box spans the columns plus
                    // the spacing between them.
                    let share = ((w - spacing * (p.colspan - 1) as f32)
                        / p.colspan as f32).max(0.0);
                    for k in 0..p.colspan {
                        if grid.as_ref().map(|g| g.collapsed_cols.get(p.col + k).copied().unwrap_or(false)).unwrap_or(false) {
                            continue;
                        }
                        col_w[p.col + k] = col_w[p.col + k].max(share);
                        col_fixed[p.col + k] = true;
                    }
                    continue;
                }
            }
            if fixed_definite {
                continue;
            }
            let natural = natural_width(cell, ctx) / p.colspan as f32;
            for k in 0..p.colspan {
                if !col_fixed[p.col + k] {
                    col_w[p.col + k] = col_w[p.col + k].max(natural);
                }
            }
            let _ = ri;
        }
    }
    // Column min-content floors: auto table layout shrinks
    // columns proportionally but not below min-content (a
    // specified-width empty cell gives way to a text cell).
    let mut col_min: Vec<f32> = vec![0.0; ncols];
    for row_placed in placed.iter() {
        for p in row_placed {
            let cell = get_cell(b, p.section, p.tr_idx, p.cell_idx);
            let w = min_content_width_raw(cell, None, None, ctx) / p.colspan as f32;
            for k in 0..p.colspan {
                col_min[p.col + k] = col_min[p.col + k].max(w);
            }
        }
    }
    let spacing_total = spacing * (ncols + 1) as f32;
    let total: f32 = col_w.iter().sum();
    let outer_halves_w = grid.as_ref().map(|g| g.left_half + g.right_half).unwrap_or(0.0);
    let avail = (content_w - spacing_total - outer_halves_w).max(0.0);
    if (total - avail).abs() > 0.5 {
        if total < avail {
            // Distribute extra to non-fixed columns (or all).
            let flexible: Vec<usize> = (0..ncols).filter(|&i| !col_fixed[i]).collect();
            let targets = if flexible.is_empty() {
                (0..ncols).filter(|&i| {
                    !grid.as_ref().map(|g| g.collapsed_cols.get(i).copied().unwrap_or(false)).unwrap_or(false)
                }).collect::<Vec<_>>()
            } else { flexible };
            let extra = (avail - total) / targets.len() as f32;
            for i in targets {
                col_w[i] += extra;
            }
        } else if !b.styles.table_layout_fixed {
            // Proportional shrink with min-content floors:
            // columns that would fall below their floor are
            // fixed there and the rest re-scale.
            let mut fixed = vec![false; ncols];
            for ci in 0..ncols {
                if grid.as_ref().map(|g| g.collapsed_cols.get(ci).copied().unwrap_or(false)).unwrap_or(false) {
                    col_w[ci] = 0.0;
                    col_min[ci] = 0.0;
                    fixed[ci] = true;
                }
            }
            loop {
                let fixed_sum: f32 = (0..ncols).filter(|&i| fixed[i]).map(|i| col_w[i]).sum();
                let pref_sum: f32 = (0..ncols).filter(|&i| !fixed[i]).map(|i| col_w[i]).sum();
                if pref_sum <= 0.0 {
                    break;
                }
                let scale = ((avail - fixed_sum).max(0.0) / pref_sum).min(1.0);
                let mut newly = false;
                for ci in 0..ncols {
                    if !fixed[ci] && col_w[ci] * scale < col_min[ci] - 0.01 {
                        col_w[ci] = col_min[ci];
                        fixed[ci] = true;
                        newly = true;
                    }
                }
                if !newly {
                    for ci in 0..ncols {
                        if !fixed[ci] {
                            col_w[ci] = if grid.is_some() {
                                (col_w[ci] * scale).max(0.0)
                            } else {
                                (col_w[ci] * scale).max(8.0_f32.min(col_min[ci].max(8.0)))
                            };
                        }
                    }
                    break;
                }
            }
        }
    }
    // Lay out cells at column widths; row heights.
    let nrows = rows.len();
    let mut row_h: Vec<f32> = vec![0.0; nrows];
    for (ri, row_placed) in placed.iter().enumerate() {
        for p in row_placed {
            let cell_w: f32 = col_w[p.col..p.col + p.colspan].iter().sum::<f32>()
                + spacing * (p.colspan.saturating_sub(1)) as f32;
            let dims = Dimensions {
                width: cell_w,
                height: definite_height,
                forced_width: Some(cell_w),
                forced_height: None,
                shrink: false,
                indefinite_height: false,
                    pct_max_only: false,
            };
            let cell = get_cell_mut(b, p.section, p.tr_idx, p.cell_idx);
            cell.x = 0.0;
            cell.y = 0.0;
            calculate_layout(cell, &dims, ctx, abs_cb, abs_pos, &[]);
            if p.rowspan == 1 {
                let float_bottom = cell.escaping_floats.iter()
                    .map(|f| f.y_end)
                    .fold(0.0f32, f32::max);
                row_h[ri] = row_h[ri].max(cell.height).max(float_bottom);
            }
        }
        // Row specified height.
        let (section, tr_idx) = rows[ri];
        let tr = match section {
            None => &b.children[tr_idx],
            Some(s) => &b.children[s].children[tr_idx],
        };
        if let Some(raw) = &tr.styles.height {
            if let Some(v) = eval(raw, definite_height.unwrap_or(0.0), tr.styles.font_size, ctx) {
                row_h[ri] = row_h[ri].max(v);
            }
        }
        if grid.as_ref().map(|g| g.collapsed_rows.get(ri).copied().unwrap_or(false)).unwrap_or(false) {
            row_h[ri] = 0.0;
        } else if row_h[ri] == 0.0 && !placed[ri].is_empty() && grid.is_none() {
            // A row of genuinely empty cells has zero height;
            // the line-height strut only applies when a cell
            // actually generates a line box (text / br /
            // inline-level content) that measured zero.
            fn has_line_content(b: &LayoutBox) -> bool {
                b.children.iter().any(|c| {
                    c.box_type != BoxType::None
                        && !c.is_out_of_flow()
                        && c.styles.float == Float::None
                        && (c.tag == "br"
                            || (c.text.is_some() && !is_whitespace_text(c))
                            || (c.is_inline_level() && c.text.is_none())
                            || has_line_content(c))
                })
            }
            if placed[ri].iter().any(|p| {
                has_line_content(get_cell(b, p.section, p.tr_idx, p.cell_idx))
            }) {
                row_h[ri] = b.styles.line_height(ctx);
            }
        }
    }
    // Rowspan cells: grow spanned rows if the cell is taller.
    for (ri, row_placed) in placed.iter().enumerate() {
        for p in row_placed {
            if p.rowspan > 1 {
                let cell_h = get_cell(b, p.section, p.tr_idx, p.cell_idx).height;
                let spanned: f32 = row_h[ri..(ri + p.rowspan).min(nrows)].iter().sum::<f32>()
                    + spacing * (p.rowspan.saturating_sub(1)) as f32;
                if cell_h > spanned {
                    let extra = (cell_h - spanned) / p.rowspan as f32;
                    for r in ri..(ri + p.rowspan).min(nrows) {
                        row_h[r] += extra;
                    }
                }
            }
        }
    }
    // A definite table height taller than the grid (e.g. a
    // stretched table flex item) distributes the extra over
    // the rows.
    if let Some(dh) = definite_height {
        let captions_h = content_y - (b.border.top + b.padding.top);
        let grid_h = row_h.iter().sum::<f32>() + spacing * (nrows + 1) as f32;
        // A specified table height sizes the grid; captions
        // add outside it. A forced height (flex stretch of an
        // auto-height table) sizes the whole wrapper.
        let avail_h = if b.styles.height.is_some() {
            (dh - extras_h(b)).max(0.0)
        } else {
            (dh - extras_h(b) - captions_h - bottom_captions_h).max(0.0)
        };
        if avail_h > grid_h + 0.5 && nrows > 0 {
            let extra = (avail_h - grid_h) / nrows as f32;
            for h in row_h.iter_mut() {
                *h += extra;
            }
        }
    }
    // Positions.
    let mut col_x: Vec<f32> = Vec::new();
    let mut acc = content_x + spacing
        + grid.as_ref().map(|g| g.left_half).unwrap_or(0.0);
    for w in &col_w {
        col_x.push(acc);
        acc += w + spacing;
    }
    let mut row_y: Vec<f32> = Vec::new();
    let mut acc = content_y + spacing
        + grid.as_ref().map(|g| g.top_half).unwrap_or(0.0);
    for h in &row_h {
        row_y.push(acc);
        acc += h + spacing;
    }
    // Section/tr boxes. A section spans the full extent of its
    // rows; each tr is offset within its section.
    let table_w = col_x.last().copied().unwrap_or(content_x)
        + col_w.last().copied().unwrap_or(0.0)
        - content_x
        + grid.as_ref().map(|g| g.right_half).unwrap_or(0.0);
    for (ri, (section, tr_idx)) in rows.iter().enumerate() {
        match section {
            None => {
                let tr = &mut b.children[*tr_idx];
                tr.x = content_x;
                tr.y = row_y[ri];
                tr.width = table_w.max(content_w);
                tr.height = row_h[ri];
                tr.content_width = tr.width;
                tr.content_height = row_h[ri];
            }
            Some(s) => {
                // Section extent = first..last row belonging to it.
                let mut sec_top = row_y[ri];
                let mut sec_bottom = row_y[ri] + row_h[ri];
                for (rj, (sec2, _)) in rows.iter().enumerate() {
                    if *sec2 == Some(*s) {
                        sec_top = sec_top.min(row_y[rj]);
                        sec_bottom = sec_bottom.max(row_y[rj] + row_h[rj]);
                    }
                }
                let section_box = &mut b.children[*s];
                section_box.x = content_x;
                section_box.y = sec_top;
                section_box.width = table_w.max(content_w);
                section_box.height = sec_bottom - sec_top;
                section_box.content_width = section_box.width;
                section_box.content_height = section_box.height;
                let tr = &mut section_box.children[*tr_idx];
                tr.x = 0.0;
                tr.y = row_y[ri] - sec_top;
                tr.width = table_w.max(content_w);
                tr.height = row_h[ri];
                tr.content_width = tr.width;
                tr.content_height = row_h[ri];
            }
        }
    }
    for (ri, row_placed) in placed.iter().enumerate() {
        for p in row_placed {
            let cell_w: f32 = col_w[p.col..p.col + p.colspan].iter().sum::<f32>()
                + spacing * (p.colspan.saturating_sub(1)) as f32;
            let cell_h: f32 = row_h[ri..(ri + p.rowspan).min(nrows)].iter().sum::<f32>()
                + spacing * (p.rowspan.saturating_sub(1)) as f32;
            let cell = get_cell_mut(b, p.section, p.tr_idx, p.cell_idx);
            // Coordinates are relative to the tr (which sits at
            // content_x,row_y) or section box at same origin.
            cell.x = col_x[p.col] - content_x;
            cell.y = 0.0;
            let content_h = cell.content_height;
            cell.width = cell_w;
            cell.height = cell_h;
            cell.content_width = (cell_w - extras_w(cell)).max(0.0);
            cell.content_height = (cell_h - extras_h(cell)).max(0.0);
            // Vertical alignment of cell content.
            let valign = cell
                .attr("valign")
                .map(|v| v.to_ascii_lowercase())
                .unwrap_or_default();
            let float_bottom = cell.escaping_floats.iter()
                .map(|f| f.y_end)
                .fold(0.0f32, f32::max);
            let extra = (cell.content_height
                - content_h.max(float_bottom)).max(0.0);
            let dy = match (valign.as_str(), cell.styles.vertical_align) {
                ("top", _) | (_, VerticalAlign::Top) => 0.0,
                ("bottom", _) | (_, VerticalAlign::Bottom) => extra,
                ("middle", _) | (_, VerticalAlign::Middle) => extra / 2.0,
                // Baseline (initial / anonymous cell): content
                // starts at the cell top in a single-baseline
                // row; multi-cell baseline alignment is the
                // row-height computation's job.
                _ => 0.0,
            };
            if dy > 0.5 {
                for child in cell.children.iter_mut() {
                    child.y += dy;
                }
            }
            // In vertical writing modes vertical-align aligns
            // along the block axis (horizontal): shift the
            // content from the block-start edge by the same
            // top/middle/bottom fraction.
            if cell.styles.is_vertical() {
                let mut min_x = f32::MAX;
                let mut max_x = f32::MIN;
                for child in cell.children.iter() {
                    if child.box_type == BoxType::None || child.is_out_of_flow() {
                        continue;
                    }
                    min_x = min_x.min(child.x - child.margin.left);
                    max_x = max_x.max(child.x + child.width + child.margin.right);
                }
                if max_x > min_x {
                    let extra_w = (cell.content_width - (max_x - min_x)).max(0.0);
                    let frac = match (valign.as_str(), cell.styles.vertical_align) {
                        ("top", _) | (_, VerticalAlign::Top) => 0.0,
                        ("bottom", _) | (_, VerticalAlign::Bottom) => 1.0,
                        _ => 0.5,
                    };
                    let shift = extra_w * frac;
                    let dx = if cell.styles.block_rtl() { -shift } else { shift };
                    if dx.abs() > 0.5 {
                        for child in cell.children.iter_mut() {
                            child.x += dx;
                        }
                    }
                }
            }
        }
    }
    if let Some(grid) = &grid {
        // Winning border segments, centred on the grid lines.
        // Vertical segments span their row; horizontal segments
        // extend across the intersections with the vertical
        // borders at their ends (but not past the table edge:
        // the outer extension is exactly the outer half).
        let mut gx: Vec<f32> = col_x.clone();
        gx.push(col_x.last().copied().unwrap_or(content_x)
            + col_w.last().copied().unwrap_or(0.0));
        let mut gy: Vec<f32> = row_y.clone();
        gy.push(row_y.last().copied().unwrap_or(content_y)
            + row_h.last().copied().unwrap_or(0.0));
        let mut segments: Vec<CollapsedBorder> = Vec::new();
        for ri in 0..nrows {
            for c in 0..=ncols {
                let win = &grid.win_v[ri][c];
                if win.width > 0.0 && row_h[ri] > 0.0 {
                    segments.push(CollapsedBorder {
                        x: gx[c] - win.width / 2.0,
                        y: gy[ri],
                        w: win.width,
                        h: row_h[ri],
                        color: win.color,
                        style: win.style.clone(),
                    });
                }
            }
        }
        for r in 0..=nrows {
            // Corners are covered by the wider of the vertical
            // borders above and below this grid line (an empty
            // row has no vertical borders of its own, but the
            // cells beside it still meet the horizontal border).
            let vwin = |c: usize| -> f32 {
                let above = if r > 0 { grid.win_v[r - 1][c].width } else { 0.0 };
                let below = if r < nrows { grid.win_v[r][c].width } else { 0.0 };
                above.max(below)
            };
            for c in 0..ncols {
                let win = &grid.win_h[r][c];
                if win.width > 0.0 {
                    let x0 = gx[c] - vwin(c) / 2.0;
                    let x1 = gx[c + 1] + vwin(c + 1) / 2.0;
                    segments.push(CollapsedBorder {
                        x: x0,
                        y: gy[r] - win.width / 2.0,
                        w: (x1 - x0).max(0.0),
                        h: win.width,
                        color: win.color,
                        style: win.style.clone(),
                    });
                }
            }
        }
        b.collapsed_borders = segments;
    }
    let outer_halves_h = grid.as_ref().map(|g| g.top_half + g.bottom_half).unwrap_or(0.0);
    let total_h = row_h.iter().sum::<f32>() + spacing * (nrows + 1) as f32 + outer_halves_h;
    let mut bottom_y = content_y + total_h;
    for i in 0..b.children.len() {
        if is_table_caption(&b.children[i]) && b.children[i].styles.caption_bottom {
            let dims = Dimensions::child(content_w, None);
            let child = &mut b.children[i];
            child.x = content_x;
            child.y = bottom_y;
            calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + bottom_y), &[]);
            bottom_y += child.height;
        }
    }
    bottom_y - (b.border.top + b.padding.top)
}

fn get_cell<'a>(b: &'a LayoutBox, section: Option<usize>, tr_idx: usize, cell_idx: usize) -> &'a LayoutBox {
    match section {
        None => &b.children[tr_idx].children[cell_idx],
        Some(s) => &b.children[s].children[tr_idx].children[cell_idx],
    }
}
fn get_cell_mut<'a>(
    b: &'a mut LayoutBox,
    section: Option<usize>,
    tr_idx: usize,
    cell_idx: usize,
) -> &'a mut LayoutBox {
    match section {
        None => &mut b.children[tr_idx].children[cell_idx],
        Some(s) => &mut b.children[s].children[tr_idx].children[cell_idx],
    }
}

// ---------------------------------------------------------------------
// MathML layout (recognisable approximation)
// ---------------------------------------------------------------------

fn layout_math(
    b: &mut LayoutBox,
    definite_height: Option<f32>,
    ctx: &Ctx,
    abs_cb: AbsCb,
    abs_pos: (f32, f32),
) -> f32 {
    let content_x = b.border.left + b.padding.left;
    let content_y = b.border.top + b.padding.top;
    let content_w = b.content_width;
    let _ = definite_height;
    match b.tag.as_str() {
        "mfrac" => {
            // Numerator over denominator with a rule between.
            let mut widths = Vec::new();
            for i in 0..b.children.len() {
                let dims = Dimensions::shrink(content_w, None);
                let child = &mut b.children[i];
                child.x = content_x;
                child.y = content_y;
                calculate_layout(child, &dims, ctx, abs_cb, abs_pos, &[]);
                widths.push(child.width);
            }
            let w = widths.iter().copied().fold(0.0, f32::max);
            let mut y = content_y;
            for i in 0..b.children.len() {
                let child = &mut b.children[i];
                child.x = content_x + (w - child.width) / 2.0;
                child.y = y;
                y += child.height;
                if i == 0 && b.children.len() > 1 {
                    // Fraction rule: top border on denominator.
                    y += 2.0;
                }
            }
            if b.children.len() > 1 {
                let den = &mut b.children[1];
                den.border.top = 1.0;
                den.styles.border_color[0] = den.styles.color;
                den.styles.border_style[0] = String::from("solid");
                den.y += 1.0;
                y += 1.0;
            }
            y - content_y
        }
        "msup" | "msub" | "msubsup" => {
            if b.children.is_empty() {
                return b.styles.line_height(ctx);
            }
            for i in 0..b.children.len() {
                let dims = Dimensions::shrink(content_w, None);
                let child = &mut b.children[i];
                child.x = content_x;
                child.y = content_y;
                calculate_layout(child, &dims, ctx, abs_cb, abs_pos, &[]);
            }
            let base_w = b.children[0].width;
            let base_h = b.children[0].height;
            let fs = b.styles.font_size;
            let mut total_h = base_h;
            match b.tag.as_str() {
                "msup" => {
                    if b.children.len() > 1 {
                        b.children[1].x = content_x + base_w;
                        b.children[1].y = content_y;
                        b.children[0].y = content_y + fs * 0.35;
                        total_h = base_h + fs * 0.35;
                    }
                }
                "msub" => {
                    if b.children.len() > 1 {
                        b.children[1].x = content_x + base_w;
                        b.children[1].y = content_y + base_h - b.children[1].height + fs * 0.2;
                        total_h = base_h + fs * 0.2;
                    }
                }
                _ => {
                    if b.children.len() > 2 {
                        b.children[1].x = content_x + base_w;
                        b.children[1].y = content_y + base_h - b.children[1].height + fs * 0.2;
                        b.children[2].x = content_x + base_w;
                        b.children[2].y = content_y;
                        b.children[0].y = content_y + fs * 0.35;
                        total_h = base_h + fs * 0.55;
                    }
                }
            }
            total_h
        }
        "msqrt" | "mroot" => {
            // Radical sign is painted by render (tag check); here
            // reserve its width and add an overline via top border
            // on the radicand wrapper children.
            let radical_w = b.styles.font_size * 0.7;
            let mut x = content_x + radical_w;
            let mut h = 0.0f32;
            let start = 0; // mroot index child (i == 1) is skipped in the loop below
            for i in start..b.children.len() {
                if b.tag == "mroot" && i == 1 {
                    continue; // index placed separately
                }
                let dims = Dimensions::shrink(content_w, None);
                let child = &mut b.children[i];
                child.x = x;
                child.y = content_y + 3.0;
                calculate_layout(child, &dims, ctx, abs_cb, abs_pos, &[]);
                x += child.width;
                h = h.max(child.height);
            }
            if b.tag == "mroot" && b.children.len() > 1 {
                let dims = Dimensions::shrink(content_w, None);
                let index = &mut b.children[1];
                index.x = content_x;
                index.y = content_y;
                calculate_layout(index, &dims, ctx, abs_cb, abs_pos, &[]);
            }
            // Overline.
            b.border.top = 1.0;
            b.styles.border_color[0] = b.styles.color;
            b.styles.border_style[0] = String::from("solid");
            h + 4.0
        }
        "mtable" => {
            let mut col_w: Vec<f32> = Vec::new();
            for row in &b.children {
                for (ci, cell) in row.children.iter().enumerate() {
                    let w = natural_width(cell, ctx) + 8.0;
                    if ci >= col_w.len() {
                        col_w.push(w);
                    } else {
                        col_w[ci] = col_w[ci].max(w);
                    }
                }
            }
            let mut y = content_y;
            for ri in 0..b.children.len() {
                let mut x = content_x;
                let mut row_h = 0.0f32;
                for ci in 0..b.children[ri].children.len() {
                    let dims = Dimensions::shrink(col_w.get(ci).copied().unwrap_or(content_w), None);
                    let cell = &mut b.children[ri].children[ci];
                    cell.x = x;
                    cell.y = 0.0;
                    calculate_layout(cell, &dims, ctx, abs_cb, abs_pos, &[]);
                    cell.x = x;
                    row_h = row_h.max(cell.height);
                    x += col_w.get(ci).copied().unwrap_or(cell.width);
                }
                let row = &mut b.children[ri];
                row.x = content_x;
                row.y = y;
                row.width = col_w.iter().sum();
                row.height = row_h;
                row.content_width = row.width;
                row.content_height = row_h;
                y += row_h;
            }
            y - content_y
        }
        _ => {
            // mrow/math/mstyle/mfenced/…: horizontal row, centred
            // on a common midline. mfenced adds parentheses in
            // render via tag check.
            split_text_children(b);
            let mut x = content_x;
            let mut h = 0.0f32;
            for i in 0..b.children.len() {
                if b.children[i].is_out_of_flow() {
                    continue;
                }
                // Whitespace-only text in MathML generates no
                // box and does not advance the row.
                if b.children[i]
                    .text
                    .as_deref()
                    .map(|t| t.trim().is_empty())
                    .unwrap_or(false)
                {
                    b.children[i].x = x;
                    b.children[i].y = content_y;
                    b.children[i].width = 0.0;
                    b.children[i].height = 0.0;
                    continue;
                }
                let dims = Dimensions::shrink(content_w, None);
                let child = &mut b.children[i];
                child.x = x;
                child.y = content_y;
                calculate_layout(child, &dims, ctx, abs_cb, abs_pos, &[]);
                x += child.width + child.margin.horizontal();
                h = h.max(child.height);
            }
            for child in b.children.iter_mut() {
                child.y = content_y + (h - child.height) / 2.0;
            }
            if h == 0.0 {
                h = b.styles.line_height(ctx);
            }
            h
        }
    }
}

/// Initialize layout engine
pub fn init() {
    println!("[layout] Layout engine initialized");
}
