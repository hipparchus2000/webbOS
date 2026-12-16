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
    /// Full content extent (for overflow scrollbars).
    pub scroll_width: f32,
    pub scroll_height: f32,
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
            margin_auto_left: false,
            margin_auto_right: false,
            margin_auto_top: false,
            margin_auto_bottom: false,
            static_pos: None,
            visual_dx: 0.0,
            inline_decorated: false,
            visual_dy: 0.0,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListMarker {
    Bullet,
    Number(u32),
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
    SelfStart,
    SelfEnd,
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
) -> Align {
    let at_end = match align {
        Align::FlexStart => cross_reverse,
        Align::FlexEnd => !cross_reverse,
        Align::Start => cross_start_is_end,
        Align::End => !cross_start_is_end,
        Align::SelfStart => item_start_is_end(item, row),
        Align::SelfEnd => !item_start_is_end(item, row),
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
#[derive(Debug, Clone, Copy)]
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

#[derive(Debug, Clone, Copy)]
pub struct Gradient {
    pub from: Color,
    pub to: Color,
    /// CSS angle: 0deg = to top, 90deg = to right, 180 = to bottom.
    pub angle: f32,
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
    pub background_gradient: Option<Gradient>,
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
    pub grid_column: Option<String>,
    pub grid_row: Option<String>,
    pub transform: Transform,
    pub text_underline: bool,
    pub text_strike: bool,
    pub vertical_align: VerticalAlign,
    pub float: Float,
    pub clear: String,
    pub list_style_none: bool,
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
    /// display: flow-root (block box establishing a BFC).
    pub flow_root: bool,
    /// `content` value (generated content on ::before/::after).
    pub content: Option<String>,
    pub counter_reset: Option<String>,
    pub counter_increment: Option<String>,
    pub counter_set: Option<String>,
    /// clip: rect(top, right, bottom, left); None side = auto.
    pub clip_rect: Option<[Option<String>; 4]>,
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
            background_gradient: None,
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
            grid_column: None,
            grid_row: None,
            transform: Transform::identity(),
            text_underline: false,
            text_strike: false,
            vertical_align: VerticalAlign::Baseline,
            float: Float::None,
            clear: String::new(),
            list_style_none: false,
            letter_spacing: 0.0,
            text_overflow_ellipsis: false,
            break_word: false,
            aspect_ratio: None,
            box_shadow: None,
            border_collapse: false,
            border_spacing: 2.0,
            object_fit_cover: false,
            table_layout_fixed: false,
            flow_root: false,
            content: None,
            counter_reset: None,
            counter_increment: None,
            counter_set: None,
            clip_rect: None,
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
        s.visibility_hidden = parent.visibility_hidden;
        s.letter_spacing = parent.letter_spacing;
        s.list_style_none = parent.list_style_none;
        s.border_collapse = parent.border_collapse;
        s.border_spacing = parent.border_spacing;
        s.writing_mode = parent.writing_mode;
        s.direction_rtl = parent.direction_rtl;
        s
    }
    pub fn line_height(&self, ctx: &Ctx) -> f32 {
        if let Some(len) = &self.line_height_len {
            if let Some(v) = eval(len, self.font_size, self.font_size, ctx) {
                return v.max(0.0);
            }
        }
        self.font_size * self.line_height_factor.unwrap_or(1.2)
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
    let ctx = Ctx { vw, vh, root_font: root_styles.font_size };
    let root_ctx = ElemCtx::root(&document.root);
    let mut ancestors: Vec<ElemCtx> = Vec::new();
    let mut vars: Vec<(String, String)> = Vec::new();
    let mut counters: Vec<(String, i32, usize)> = Vec::new();
    let mut root_box = build_layout_tree(
        &document.root,
        &root_styles,
        "",
        &cascade,
        &mut ancestors,
        root_ctx,
        &mut vars,
        &mut counters,
        &ctx,
        false,
    );
    let containing = Dimensions {
        width: vw,
        height: Some(vh),
        forced_width: None,
        forced_height: None,
        shrink: false,
    };
    let abs_cb = AbsCb { x: 0.0, y: 0.0, width: vw, height: vh };
    split_block_in_inline(&mut root_box);
    root_box.x = 0.0;
    root_box.y = 0.0;
    calculate_layout(&mut root_box, &containing, &ctx, abs_cb, (0.0, 0.0));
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
}

impl Dimensions {
    fn child(width: f32, height: Option<f32>) -> Self {
        Self { width, height, forced_width: None, forced_height: None, shrink: false }
    }
    fn shrink(width: f32, height: Option<f32>) -> Self {
        Self { width, height, forced_width: None, forced_height: None, shrink: true }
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
}

// ---------------------------------------------------------------------
// Tree building + style computation
// ---------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_layout_tree<'a>(
    element: &'a Element,
    inherited: &LayoutStyles,
    dom_path: &str,
    cascade: &Cascade,
    ancestors: &mut Vec<ElemCtx<'a>>,
    ctx_elem: ElemCtx<'a>,
    vars: &mut Vec<(String, String)>,
    counters: &mut Vec<(String, i32, usize)>,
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
    layout_box.image = element.image.clone();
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
            element, &layout_box.styles, &decls, counters, depth,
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
                    ctx,
                    layout_box.is_link,
                );
                if child_box.box_type == BoxType::None && elem.tag != "col" {
                    // <col> is display:none but carries the column
                    // width for table-layout:fixed; keep its box
                    // (render skips BoxType::None) for layout_table.
                    continue;
                }
                // <img> without a decoded image: alt-text child.
                if elem.tag == "img" && elem.image.is_none() {
                    let alt = elem.get_attr("alt").unwrap_or("[image]");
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
                // List markers.
                if elem.tag == "li" && !child_box.styles.list_style_none {
                    let marker = match element.tag.as_str() {
                        "ul" => Some(ListMarker::Bullet),
                        "ol" => {
                            let start: u32 =
                                element.get_attr("start").and_then(|s| s.parse().ok()).unwrap_or(1);
                            let n = element.children[..i]
                                .iter()
                                .filter(|c| matches!(c, Node::Element(e) if e.tag == "li"))
                                .count() as u32;
                            Some(ListMarker::Number(start + n))
                        }
                        _ => None,
                    };
                    if let Some(m) = marker {
                        child_box.list_marker = Some(m);
                        if child_box.styles.padding[3] == "0" {
                            child_box.styles.padding[3] = String::from("18px");
                        }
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
                    && !parent_is_flex_or_grid
                    && !is_math_tag(&element.tag)
                    && !is_math_tag(&elem.tag)
                    && !matches!(element.tag.as_str(), "table" | "thead" | "tbody" | "tfoot" | "tr" | "select")
                    && child_box.control.is_none()
                    && child_box.svg.is_none()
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
                        && !contains_block_level(&child_box)
                    {
                        child_box.box_type = BoxType::InlineBlock;
                        child_box.inline_decorated = true;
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
                let mut text_box =
                    LayoutBox::new(&element.tag, BoxType::Inline, text_styles, dom_path);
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
            element, &layout_box.styles, &decls, counters, depth,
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
    layout_box
}

/// Insert a generated-content box with the same flattening /
/// decoration treatment as a plain inline element child.
fn push_generated_child(parent: &mut LayoutBox, mut child: LayoutBox) {
    let parent_is_flex_or_grid = matches!(
        parent.box_type,
        BoxType::Flex | BoxType::InlineFlex | BoxType::Grid | BoxType::InlineGrid
    );
    if child.box_type == BoxType::Inline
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
            && !contains_block_level(&child)
        {
            child.box_type = BoxType::InlineBlock;
            child.inline_decorated = true;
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

/// Evaluate a `content` value to text. None = no box
/// (none/normal). url()/image components contribute no text
/// but still generate the box (sized by its own styles).
fn eval_content(
    raw: &str,
    element: &Element,
    counters: &[(String, i32, usize)],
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
                    let mut parts = a.split(',');
                    let cname = parts.next().unwrap_or("").trim();
                    let style = parts.next().map(|s| s.trim()).unwrap_or("decimal");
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
                    let mut parts: Vec<String> = Vec::new();
                    let mut cur = String::new();
                    let mut quote = 0u8;
                    for ch in a.chars() {
                        if quote != 0 {
                            cur.push(ch);
                            if ch as u32 == quote as u32 {
                                quote = 0;
                            }
                        } else if ch == '"' || ch == '\'' {
                            quote = ch as u8;
                            cur.push(ch);
                        } else if ch == ',' {
                            parts.push(core::mem::take(&mut cur));
                        } else {
                            cur.push(ch);
                        }
                    }
                    parts.push(cur);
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
            "open-quote" => out.push('\u{201c}'),
            "close-quote" => out.push('\u{201d}'),
            "no-open-quote" | "no-close-quote" => {}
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
        eval_content(&content, element, counters)?
    };
    if matches!(styles.position, Position::Absolute | Position::Fixed)
        && matches!(styles.display, BoxType::Inline | BoxType::InlineBlock)
    {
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
    Some(b)
}


/// Does this inline box contain a block-level in-flow child
/// (possibly through nested inline boxes)? Such boxes split
/// around the block (CSS 2.1 anonymous block boxes).
fn contains_block_level(b: &LayoutBox) -> bool {
    b.children.iter().any(|c| {
        if c.box_type == BoxType::None || c.is_out_of_flow() || c.styles.float != Float::None {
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
            && child.styles.float == Float::None
            && !child.is_inline_level();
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
            }
            split_block_in_inline(&mut child);
            pieces.push(SplitPiece::Block(child));
        } else if child.box_type == BoxType::Inline
            && child.text.is_none()
            && child.styles.float == Float::None
            && !child.is_out_of_flow()
            && contains_block_level(&child)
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
                    SplitPiece::Block(b) => {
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
                && contains_block_level(&child)
            {
                let mut pieces: Vec<SplitPiece> = Vec::new();
                let mut current: Vec<LayoutBox> = Vec::new();
                split_inline_into(child, &mut pieces, &mut current);
                let frag_count = pieces
                    .iter()
                    .filter(|p| matches!(p, SplitPiece::Frag(..)))
                    .count();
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
                                && template.styles.background_gradient.is_none()
                                && template.styles.padding.iter().all(|p| p == "0")
                                && template.styles.border_width.iter().all(|w| w == "0")
                                && template.styles.margin[1] == "0"
                                && template.styles.margin[3] == "0"
                            {
                                // Empty undecorated fragment: no
                                // line box, margins collapse through.
                            } else {
                                let mut frag = template;
                                frag.box_type = BoxType::InlineBlock;
                                frag.inline_decorated = true;
                                frag.children = kids;
                                // Inline vertical margins and
                                // width/height do not apply.
                                frag.styles.margin[0] = String::from("0");
                                frag.styles.margin[2] = String::from("0");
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
                                out.push(frag);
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

fn has_box_decoration(styles: &LayoutStyles) -> bool {
    styles.background_color.is_some()
        || styles.background_gradient.is_some()
        || styles.padding.iter().any(|p| p != "0")
        || styles.margin.iter().any(|m| m != "0" && m != "auto")
        || styles.border_width.iter().any(|w| w != "0")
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
        | "mi" | "mn" | "mo" | "mtext" | "mspace" | "annotation" => BoxType::Inline,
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
    if matches!(element.tag.as_str(), "svg" | "iframe" | "table" | "td" | "th" | "col") {
        if let Some(w) = element.get_attr("width") {
            styles.width = Some(attr_length(w));
        }
        if let Some(h) = element.get_attr("height") {
            styles.height = Some(attr_length(h));
        }
    }
    // Percentage img width/height attributes are presentational
    // hints for the CSS size (no intrinsic ratio from them).
    if element.tag == "img" {
        if let Some(w) = element.get_attr("width") {
            if w.trim().ends_with('%') {
                styles.width = Some(attr_length(w));
            }
        }
        if let Some(h) = element.get_attr("height") {
            if h.trim().ends_with('%') {
                styles.height = Some(attr_length(h));
            }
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
    // position:absolute/fixed blockifies; float blockifies.
    if matches!(styles.position, Position::Absolute | Position::Fixed)
        && matches!(styles.display, BoxType::Inline | BoxType::InlineBlock)
    {
        styles.display = BoxType::Block;
    }
    if styles.float != Float::None && styles.display == BoxType::Inline {
        styles.display = BoxType::Block;
    }
    styles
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
    match tag {
        "body" => styles.margin = [String::from("8px"), String::from("8px"), String::from("8px"), String::from("8px")],
        "p" | "ul" | "ol" | "dl" | "blockquote" | "figure" | "pre" | "fieldset" | "form"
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
            styles.background_color = Some(Color { r: 239, g: 239, b: 239, a: 255 });
            styles.border_width = core::array::from_fn(|_| String::from("1px"));
            styles.border_style = core::array::from_fn(|_| String::from("solid"));
            styles.border_color = [Some(Color { r: 118, g: 118, b: 118, a: 255 }); 4];
            styles.padding = [String::from("1px"), String::from("6px"), String::from("1px"), String::from("6px")];
            styles.text_align = TextAlign::Center;
            styles.border_radius = Some(String::from("3px"));
        }
        "input" | "select" | "textarea" => {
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
        "th" => {
            styles.text_align = TextAlign::Center;
            styles.padding = core::array::from_fn(|_| String::from("1px"));
        }
        "td" => {
            styles.padding = core::array::from_fn(|_| String::from("1px"));
        }
        "fieldset" => {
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

fn parse_gradient(value: &str) -> Option<Gradient> {
    let low = value.to_ascii_lowercase();
    let start = low.find("linear-gradient(")?;
    let inner = &value[start + "linear-gradient(".len()..];
    let inner = inner.strip_suffix(')').unwrap_or(inner);
    let parts = css::split_top_level(inner, ',');
    let mut angle = 180.0f32;
    let mut stops: Vec<Color> = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let part = part.trim();
        let plow = part.to_ascii_lowercase();
        if i == 0 {
            if let Some(rest) = plow.strip_prefix("to ") {
                angle = match rest.trim() {
                    "top" => 0.0,
                    "right" => 90.0,
                    "bottom" => 180.0,
                    "left" => 270.0,
                    "top right" | "right top" => 45.0,
                    "bottom right" | "right bottom" => 135.0,
                    "bottom left" | "left bottom" => 225.0,
                    "top left" | "left top" => 315.0,
                    _ => 180.0,
                };
                continue;
            }
            if plow.ends_with("deg") {
                if let Ok(a) = plow.trim_end_matches("deg").trim().parse::<f32>() {
                    angle = a;
                    continue;
                }
            }
            if plow.ends_with("turn") {
                if let Ok(a) = plow.trim_end_matches("turn").trim().parse::<f32>() {
                    angle = a * 360.0;
                    continue;
                }
            }
            if plow.ends_with("rad") {
                if let Ok(a) = plow.trim_end_matches("rad").trim().parse::<f32>() {
                    angle = a * 57.29578;
                    continue;
                }
            }
        }
        // Stop: colour token first (may be rgb()/hsl()/#hex/name).
        for tok in css::split_value_tokens(part) {
            if let Some(c) = parse_color(&tok) {
                stops.push(c);
                break;
            }
        }
    }
    if stops.is_empty() {
        return None;
    }
    let from = stops[0];
    let to = *stops.last().unwrap();
    Some(Gradient { from, to, angle })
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
            "margin-top" => { styles.margin[0] = computed(&inherited.margin[0]); true }
            "margin-right" => { styles.margin[1] = computed(&inherited.margin[1]); true }
            "margin-bottom" => { styles.margin[2] = computed(&inherited.margin[2]); true }
            "margin-left" => { styles.margin[3] = computed(&inherited.margin[3]); true }
            "padding-top" => { styles.padding[0] = computed(&inherited.padding[0]); true }
            "padding-right" => { styles.padding[1] = computed(&inherited.padding[1]); true }
            "padding-bottom" => { styles.padding[2] = computed(&inherited.padding[2]); true }
            "padding-left" => { styles.padding[3] = computed(&inherited.padding[3]); true }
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
            "visibility" => { styles.visibility_hidden = false; return; }
            _ => {}
        }
    }
    match prop {
        "display" => {
            // Two-value syntax: "inline flow-root", "block flex", ...
            styles.flow_root = low.contains("flow-root");
            styles.display = match low.as_str() {
                "none" => BoxType::None,
                "inline" => BoxType::Inline,
                "inline-block" => BoxType::InlineBlock,
                "flex" => BoxType::Flex,
                "inline-flex" => BoxType::InlineFlex,
                "grid" => BoxType::Grid,
                "inline-grid" => BoxType::InlineGrid,
                "table" | "inline-table" => BoxType::Table,
                "contents" => BoxType::Block, // approx: box remains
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
        | "inset-inline-start" | "inset-inline-end" | "inset-block-start"
        | "inset-block-end" => {
            // Physical side index [top, right, bottom, left].
            let vertical = !matches!(styles.writing_mode, WritingMode::HorizontalTb);
            let rtl = styles.direction_rtl;
            let is_inline = prop.contains("inline");
            let is_start = prop.ends_with("start")
                || prop.ends_with("start-width");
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
                styles.border_width[side] = String::from(v);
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
            if low == "transparent" {
                styles.background_color = Some(Color { r: 0, g: 0, b: 0, a: 0 });
                styles.background_gradient = None;
            } else if let Some(c) = parse_color(v) {
                styles.background_color = Some(c);
                styles.background_gradient = None;
            }
        }
        "background" | "background-image" => {
            if low == "none" {
                styles.background_gradient = None;
                if prop == "background" {
                    styles.background_color = None;
                }
            } else if let Some(g) = parse_gradient(v) {
                styles.background_gradient = Some(g);
                styles.background_color = Some(g.from);
            } else if low.contains("radial-gradient") || low.contains("conic-gradient") {
                // Approx: first colour stop as solid.
                for tok in css::split_value_tokens(v) {
                    if let Some(c) = parse_color(&tok) {
                        styles.background_color = Some(c);
                        break;
                    }
                }
            }
            // url(...) backgrounds: not painted (no fetch in layout).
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
                styles.font_size = styles.font_size.clamp(6.0, 200.0);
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
            styles.flex_wrap = matches!(low.as_str(), "wrap" | "wrap-reverse" | "balance");
            styles.flex_wrap_reverse = low == "wrap-reverse";
            styles.flex_wrap_balance = low == "balance";
        }
        "writing-mode" => {
            styles.writing_mode = match low.as_str() {
                "vertical-rl" => WritingMode::VerticalRl,
                "vertical-lr" => WritingMode::VerticalLr,
                "sideways-rl" => WritingMode::SidewaysRl,
                "sideways-lr" => WritingMode::SidewaysLr,
                _ => WritingMode::HorizontalTb,
            };
        }
        "direction" => styles.direction_rtl = low == "rtl",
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
        "row-gap" => styles.row_gap = opt_len(v),
        "column-gap" => styles.column_gap = opt_len(v),
        // gap shorthand: <row-gap> [<column-gap>]; calc() may
        // contain spaces, so split on top-level whitespace only.
        "gap" => {
            let parts = split_top_level_ws(v);
            if let Some(r) = parts.first() {
                styles.row_gap = opt_len(r);
                styles.column_gap = opt_len(parts.get(1).unwrap_or(r));
            }
        }
        "flex-grow" => styles.flex_grow = v.parse().unwrap_or(0.0),
        "flex-shrink" => styles.flex_shrink = v.parse().unwrap_or(1.0),
        "flex-basis" => styles.flex_basis = opt_len(v),
        "order" => styles.order = v.parse().unwrap_or(0),
        "grid-template-columns" => styles.grid_template_columns = Some(String::from(v)),
        "grid-template-rows" => styles.grid_template_rows = Some(String::from(v)),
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
        }
        "float" => {
            styles.float = match low.as_str() {
                "left" => Float::Left,
                "right" => Float::Right,
                _ => Float::None,
            };
        }
        "clear" => styles.clear = low.clone(),
        "list-style-type" => styles.list_style_none = low == "none",
        "letter-spacing" => {
            styles.letter_spacing =
                if low == "normal" { 0.0 } else { eval(v, styles.font_size, styles.font_size, ctx).unwrap_or(0.0) };
        }
        "text-overflow" => styles.text_overflow_ellipsis = low == "ellipsis",
        "overflow-wrap" | "word-wrap" | "word-break" => {
            styles.break_word = low.contains("break") || low == "anywhere";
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
        "flex-start" => Justify::FlexStart,
        "flex-end" => Justify::FlexEnd,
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
        "flex-start" => Align::FlexStart,
        "flex-end" => Align::FlexEnd,
        "start" => Align::Start,
        "end" => Align::End,
        "self-start" => Align::SelfStart,
        "self-end" => Align::SelfEnd,
        "center" => Align::Center,
        "baseline" | "first baseline" | "last baseline" => Align::Baseline,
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

fn text_width(b: &LayoutBox, text: &str) -> f32 {
    measure_text_width(text, b.styles.font_size)
        + b.styles.letter_spacing * text.chars().count() as f32
}

/// Resolve padding/border/margin edges against containing width.
fn resolve_edges(b: &mut LayoutBox, containing_width: f32, ctx: &Ctx) {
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
    if b.tag == "table" && b.styles.border_collapse {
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
    let raw = b.styles.width.as_ref()?;
    let v = eval(raw, containing_width, b.styles.font_size, ctx)?;
    Some(if b.styles.box_sizing_border { v } else { v + extras_w(b) })
}
fn specified_height(b: &LayoutBox, containing: &Dimensions, ctx: &Ctx) -> Option<f32> {
    let raw = b.styles.height.as_ref()?;
    if raw.contains('%') && containing.height.is_none() {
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
}

fn sizing_keyword(raw: &str) -> Option<SizingKw> {
    let low = raw.trim().to_ascii_lowercase();
    match low.as_str() {
        "max-content" => Some(SizingKw::MaxContent),
        "min-content" => Some(SizingKw::MinContent),
        "fit-content" => Some(SizingKw::FitContent(None)),
        _ => {
            let inner = low.strip_prefix("fit-content(")?.strip_suffix(')')?;
            Some(SizingKw::FitContent(Some(String::from(inner.trim()))))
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
    if img.intrinsic_height.is_some() || img.intrinsic_ratio.is_some() {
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
    if img.intrinsic_width.is_some() || img.intrinsic_ratio.is_some() {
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
            let (w, h) = svg_intrinsic(b, ctx);
            if w > 0.0 && h > 0.0 { Some(w / h) } else { None }
        }
        _ => None,
    }
}

fn extras_estimate_w(b: &LayoutBox, ctx: &Ctx) -> f32 {
    edge_estimate(&b.styles.padding, b, ctx) + edge_estimate(&b.styles.border_width, b, ctx)
}
fn extras_estimate_h(b: &LayoutBox, ctx: &Ctx) -> f32 {
    edge_estimate_v(&b.styles.padding, b, ctx) + edge_estimate_v(&b.styles.border_width, b, ctx)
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
fn definite_width_value(b: &LayoutBox, basis: Option<f32>, ctx: &Ctx) -> Option<f32> {
    let raw = b.styles.width.as_ref()?;
    if sizing_keyword(raw).is_some() {
        return None;
    }
    if raw.contains('%') && basis.is_none() {
        return None;
    }
    let v = eval(raw, basis.unwrap_or(0.0), b.styles.font_size, ctx)?;
    Some(if b.styles.box_sizing_border { v } else { v + extras_estimate_w(b, ctx) })
}

/// Border-box width transferred through the aspect ratio from a
/// definite border-box height.
fn width_from_height(b: &LayoutBox, border_h: f32, ctx: &Ctx) -> Option<f32> {
    let ratio = intrinsic_ratio(b, ctx)?;
    let content_h = (border_h - extras_estimate_h(b, ctx)).max(0.0);
    Some(content_h * ratio + extras_estimate_w(b, ctx))
}
fn height_from_width(b: &LayoutBox, border_w: f32, ctx: &Ctx) -> Option<f32> {
    let ratio = intrinsic_ratio(b, ctx)?;
    let content_w = (border_w - extras_estimate_w(b, ctx)).max(0.0);
    Some(content_w / ratio + extras_estimate_h(b, ctx))
}

fn has_intrinsic_content(b: &LayoutBox) -> bool {
    b.text.is_some() || !b.children.is_empty() || b.image.is_some()
        || b.control.is_some() || b.svg.is_some()
        || matches!(b.tag.as_str(), "img" | "canvas" | "video" | "iframe" | "embed" | "object" | "input")
}

fn clamp_width(b: &LayoutBox, mut w: f32, containing_width: f32, ctx: &Ctx) -> f32 {
    let conv = |v: f32| if b.styles.box_sizing_border { v } else { v + extras_w(b) };
    // Intrinsic keyword limits resolve against the content; a
    // contentless probe box (clamp_main) only carries its extras.
    let kw_width = |raw: &str| -> Option<f32> {
        match sizing_keyword(raw)? {
            SizingKw::MaxContent | SizingKw::FitContent(_) => {
                Some(if has_intrinsic_content(b) { natural_width(b, ctx) } else { extras_w(b) })
            }
            SizingKw::MinContent => {
                Some(if has_intrinsic_content(b) { min_content_width_raw(b, None, None, ctx) } else { extras_w(b) })
            }
        }
    };
    if let Some(min) = &b.styles.min_width {
        if let Some(v) = kw_width(min) {
            w = w.max(v);
        } else if let Some(v) = eval(min, containing_width, b.styles.font_size, ctx) {
            w = w.max(conv(v));
        }
    }
    if let Some(max) = &b.styles.max_width {
        if let Some(v) = kw_width(max) {
            w = w.min(v);
        } else if let Some(v) = eval(max, containing_width, b.styles.font_size, ctx) {
            w = w.min(conv(v));
        }
    }
    w.max(0.0)
}
fn clamp_height(b: &LayoutBox, mut h: f32, containing: &Dimensions, ctx: &Ctx) -> f32 {
    let conv = |v: f32| if b.styles.box_sizing_border { v } else { v + extras_h(b) };
    let kw_height = |raw: &str| -> Option<f32> {
        match sizing_keyword(raw)? {
            SizingKw::MaxContent | SizingKw::FitContent(_) => Some(
                if has_intrinsic_content(b) {
                    natural_height(b, b.content_width.max(natural_width(b, ctx)), ctx)
                } else {
                    extras_h(b)
                },
            ),
            SizingKw::MinContent => Some(
                if has_intrinsic_content(b) {
                    natural_height(b, min_content_width_raw(b, None, None, ctx), ctx)
                } else {
                    extras_h(b)
                },
            ),
        }
    };
    if let Some(min) = &b.styles.min_height {
        if let Some(v) = kw_height(min) {
            h = h.max(v);
        } else if !(min.contains('%') && containing.height.is_none()) {
            if let Some(v) = eval(min, containing.height.unwrap_or(0.0), b.styles.font_size, ctx) {
                h = h.max(conv(v));
            }
        }
    }
    if let Some(max) = &b.styles.max_height {
        if let Some(v) = kw_height(max) {
            h = h.min(v);
        } else if !(max.contains('%') && containing.height.is_none()) {
            if let Some(v) = eval(max, containing.height.unwrap_or(0.0), b.styles.font_size, ctx) {
                h = h.min(conv(v));
            }
        }
    }
    h.max(0.0)
}

/// Natural (max-content) border-box width, margins excluded.
fn is_whitespace_text(b: &LayoutBox) -> bool {
    b.text.as_deref().map(|t| t.trim().is_empty()).unwrap_or(false)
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
    natural_width_hb_inner(b, height_basis, forced_h, false, ctx)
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
    natural_width_hb_inner(b, height_basis, forced_h, true, ctx)
}

fn natural_width_hb_inner(
    b: &LayoutBox,
    height_basis: Option<f32>,
    forced_h: Option<f32>,
    raw: bool,
    ctx: &Ctx,
) -> f32 {
    if let Some(raw) = &b.styles.width {
        match sizing_keyword(raw) {
            Some(SizingKw::MinContent) => return min_content_width_hb(b, height_basis, forced_h, ctx),
            Some(_) => {}
            None => {
                if let Some(w) = definite_width_value(b, None, ctx) {
                    return w.max(0.0);
                }
            }
        }
    }
    let own_def_h = forced_h.or_else(|| definite_height_value(b, height_basis, ctx));
    if let Some(h) = own_def_h {
        if b.styles.width.is_none() || b.styles.width.as_ref().map(|w| sizing_keyword(w).is_some()).unwrap_or(false) {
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
    if raw {
        (content + extras_estimate_w(b, ctx)).max(0.0)
    } else {
        clamp_intrinsic_width(b, content + extras_estimate_w(b, ctx), ctx)
    }
}

/// Apply definite-length min/max-width to an intrinsic width.
fn clamp_intrinsic_width(b: &LayoutBox, mut w: f32, ctx: &Ctx) -> f32 {
    let conv = |v: f32| if b.styles.box_sizing_border { v } else { v + extras_estimate_w(b, ctx) };
    if let Some(min) = &b.styles.min_width {
        if sizing_keyword(min).is_none() && !min.contains('%') {
            if let Some(v) = eval(min, 0.0, b.styles.font_size, ctx) {
                w = w.max(conv(v));
            }
        }
    }
    if let Some(max) = &b.styles.max_width {
        if sizing_keyword(max).is_none() && !max.contains('%') {
            if let Some(v) = eval(max, 0.0, b.styles.font_size, ctx) {
                w = w.min(conv(v));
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
            Some(SizingKw::MinContent) => {}
            None => {
                if let Some(w) = definite_width_value(b, None, ctx) {
                    return w.max(0.0);
                }
            }
        }
        }
    }
    let own_def_h = forced_h.or_else(|| definite_height_value(b, height_basis, ctx));
    if let Some(h) = own_def_h {
        if let Some(w) = width_from_height(b, h, ctx) {
            if b.children.is_empty() && b.text.is_none() {
                return clamp_intrinsic_width(b, w, ctx);
            }
        }
    }
    let content = min_content_content_width(b, height_basis, forced_h, ctx);
    clamp_intrinsic_width(b, content + extras_estimate_w(b, ctx), ctx)
}

fn min_content_content_width(
    b: &LayoutBox,
    height_basis: Option<f32>,
    forced_h: Option<f32>,
    ctx: &Ctx,
) -> f32 {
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
                        .map(|w| text_width(b, w))
                        .fold(0.0f32, f32::max)
                }
            }
        };
    }
    if b.image.is_some() || b.control.is_some() || b.svg.is_some()
        || matches!(b.tag.as_str(), "img" | "canvas" | "video" | "iframe" | "embed" | "object" | "input" | "br")
    {
        return natural_content_width(b, ctx);
    }
    if b.children.is_empty() {
        return 0.0;
    }
    if is_math_tag(&b.tag) {
        return math_natural_width(b, ctx);
    }
    let own_def_h = forced_h.or_else(|| definite_height_value(b, height_basis, ctx));
    let child_basis = own_def_h.map(|h| (h - extras_estimate_h(b, ctx)).max(0.0));
    match b.box_type {
        BoxType::Flex | BoxType::InlineFlex => {
            let items: Vec<&LayoutBox> = b.children.iter().filter(|c| !c.is_out_of_flow() && !is_whitespace_text(c)).collect();
            let row = matches!(b.styles.flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
            if row && !b.styles.flex_wrap {
                let gap = gap_value(&b.styles.column_gap, b, 0.0, ctx);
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
            let cols = grid_tracks(b.styles.grid_template_columns.as_deref(), b, ctx);
            if cols.is_empty() {
                return b.children.iter().map(|c| min_content_width(c, ctx)).fold(0.0, f32::max);
            }
            let gap = gap_value(&b.styles.column_gap, b, 0.0, ctx);
            let mut total = gap * (cols.len().saturating_sub(1)) as f32;
            for (ci, track) in cols.iter().enumerate() {
                total += match track {
                    Track::Fixed(v) => *v,
                    _ => b
                        .children
                        .iter()
                        .skip(ci)
                        .step_by(cols.len())
                        .map(|c| min_content_width(c, ctx))
                        .fold(0.0, f32::max),
                };
            }
            total
        }
        BoxType::Table => table_natural_width(b, ctx),
        _ => {
            // Block: widest block child, or widest unbreakable
            // atom of an inline run.
            let mut widest = 0.0f32;
            for child in &b.children {
                if child.is_out_of_flow() || child.box_type == BoxType::None {
                    continue;
                }
                widest = widest.max(
                    min_content_width_hb(child, child_basis, None, ctx)
                        + margin_estimate(child, ctx),
                );
            }
            widest
        }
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
    let row = matches!(
        container.styles.flex_direction,
        FlexDirection::Row | FlexDirection::RowReverse
    );
    if row {
        if let Some(raw) = &item.styles.flex_basis {
            match sizing_keyword(raw) {
                Some(SizingKw::MinContent) => return min_content_width_hb(item, container_content_h, None, ctx),
                Some(_) => return natural_width_hb(item, container_content_h, None, ctx),
                None => {
                    if !raw.contains('%') {
                        if let Some(v) = eval(raw, 0.0, item.styles.font_size, ctx) {
                            return if item.styles.box_sizing_border {
                                v
                            } else {
                                v + extras_estimate_w(item, ctx)
                            };
                        }
                    }
                }
            }
        }
    }
    let align = resolve_align(item, item.styles.align_self.unwrap_or(container.styles.align_items), row);
    let forced_h = if row && align == Align::Stretch && item.styles.height.is_none() {
        container_content_h.map(|h| {
            (h - margin_estimate_v(item, ctx)).max(0.0)
        })
    } else if row && item.styles.height.is_none()
        && item.styles.width.is_none()
        && intrinsic_ratio(item, ctx).is_some()
        && (item.styles.min_height.is_some()
            || item.styles.max_height.is_some())
    {
        // Cross size clamped by min/max-height transfers
        // through the aspect ratio to the main size.
        let nat_w = natural_width_hb(item, container_content_h, None, ctx);
        height_from_width(item, nat_w, ctx).and_then(|h| {
            let dims = Dimensions {
                width: 0.0,
                height: container_content_h,
                forced_width: None,
                forced_height: None,
                shrink: true,
            };
            let clamped = clamp_height(item, h, &dims, ctx);
            if (clamped - h).abs() > 0.01 {
                Some(clamped)
            } else {
                None
            }
        })
    } else {
        None
    };
    if min {
        min_content_width_hb(item, container_content_h, forced_h, ctx)
    } else if unclamped {
        natural_width_hb_raw(item, container_content_h, forced_h, ctx)
    } else {
        natural_width_hb(item, container_content_h, forced_h, ctx)
    }
}

/// A flex item's height contribution. `avail_width` is the
/// width the item will be laid out at, when known.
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
    );
    if !row {
        if let Some(raw) = &item.styles.flex_basis {
            match sizing_keyword(raw) {
                Some(SizingKw::MinContent) => {
                    return natural_height(item, min_content_width(item, ctx), ctx)
                }
                Some(_) => {
                    return natural_height(
                        item,
                        avail_width.unwrap_or_else(|| natural_width(item, ctx)),
                        ctx,
                    )
                }
                None => {
                    if !raw.contains('%') {
                        if let Some(v) = eval(raw, 0.0, item.styles.font_size, ctx) {
                            return if item.styles.box_sizing_border {
                                v
                            } else {
                                v + extras_estimate_h(item, ctx)
                            };
                        }
                    }
                }
            }
        }
    }
    if let Some(h) = definite_height_value(item, None, ctx) {
        return h;
    }
    // Aspect transfer from a definite/stretched width.
    let width = definite_width_value(item, avail_width, ctx).or_else(|| {
        let align = resolve_align(item, item.styles.align_self.unwrap_or(container.styles.align_items), row);
        if !row && align == Align::Stretch {
            avail_width.map(|w| (w - margin_estimate(item, ctx)).max(0.0))
        } else {
            None
        }
    });
    if let Some(w) = width {
        if let Some(h) = height_from_width(item, w, ctx) {
            return h;
        }
    }
    let w = if min {
        min_content_width(item, ctx)
    } else {
        avail_width.unwrap_or_else(|| natural_width(item, ctx))
    };
    natural_height(item, w, ctx)
}

fn edge_estimate(raw: &[String; 4], b: &LayoutBox, ctx: &Ctx) -> f32 {
    let l = eval(&raw[3], 0.0, b.styles.font_size, ctx).unwrap_or(0.0);
    let r = eval(&raw[1], 0.0, b.styles.font_size, ctx).unwrap_or(0.0);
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
                    // Edge spaces next to inline siblings count
                    // toward shrink-to-fit width, or the container
                    // is sized too narrow and the line wraps.
                    let mut w = text_width(b, &collapsed);
                    if text.starts_with(|c: char| c.is_whitespace()) {
                        w += text_width(b, " ");
                    }
                    if text.ends_with(|c: char| c.is_whitespace()) {
                        w += text_width(b, " ");
                    }
                    w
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
        "canvas" | "video" | "iframe" | "embed" | "object" => {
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
        return 0.0;
    }
    if is_math_tag(&b.tag) {
        return math_natural_width(b, ctx);
    }
    match b.box_type {
        BoxType::Flex | BoxType::InlineFlex => {
            let items: Vec<&LayoutBox> = b.children.iter().filter(|c| !c.is_out_of_flow() && !is_whitespace_text(c)).collect();
            let own_def_h = forced_h.or_else(|| definite_height_value(b, height_basis, ctx));
            let content_h = own_def_h
                .map(|h| (h - extras_estimate_h(b, ctx)).max(0.0))
                .or_else(|| {
                    // Column wrap against a definite max-height.
                    b.styles.max_height.as_ref().and_then(|raw| {
                        if sizing_keyword(raw).is_some() || raw.contains('%') {
                            None
                        } else {
                            eval(raw, 0.0, b.styles.font_size, ctx).map(|v| {
                                if b.styles.box_sizing_border {
                                    (v - extras_estimate_h(b, ctx)).max(0.0)
                                } else {
                                    v
                                }
                            })
                        }
                    })
                });
            if matches!(b.styles.flex_direction, FlexDirection::Row | FlexDirection::RowReverse) {
                let gap = gap_value(&b.styles.column_gap, b, b.content_width, ctx);
                let mut total = 0.0;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        total += gap;
                    }
                    total += flex_item_width_contribution(item, b, content_h, false, ctx)
                        + margin_estimate(item, ctx);
                }
                total
            } else if b.styles.flex_wrap {
                if let Some(ch) = content_h {
                    // Column wrap with a definite height: simulate
                    // columns; max-content width is the sum of the
                    // column widths plus cross gaps.
                    let main_gap = gap_value(&b.styles.row_gap, b, ch, ctx);
                    let cross_gap = gap_value(&b.styles.column_gap, b, b.content_width, ctx);
                    let mut total = 0.0f32;
                    let mut col_w = 0.0f32;
                    let mut col_h = 0.0f32;
                    let mut col_items = 0usize;
                    for item in &items {
                        let iw = flex_item_width_contribution(item, b, content_h, false, ctx)
                            + margin_estimate(item, ctx);
                        let ih = flex_item_height_contribution(item, b, None, false, ctx)
                            + margin_estimate_v(item, ctx);
                        let added = if col_items == 0 { ih } else { ih + main_gap };
                        if col_items > 0 && col_h + added > ch + 0.5 {
                            total += col_w + cross_gap;
                            col_w = iw;
                            col_h = ih;
                            col_items = 1;
                        } else {
                            col_w = col_w.max(iw);
                            col_h += added;
                            col_items += 1;
                        }
                    }
                    total + col_w
                } else {
                    items
                        .iter()
                        .map(|i| {
                            flex_item_width_contribution(i, b, content_h, false, ctx)
                                + margin_estimate(i, ctx)
                        })
                        .fold(0.0, f32::max)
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
            let cols = grid_tracks(b.styles.grid_template_columns.as_deref(), b, ctx);
            if cols.is_empty() {
                return b.children.iter().map(|c| natural_width(c, ctx)).fold(0.0, f32::max);
            }
            let gap = gap_value(&b.styles.column_gap, b, b.content_width, ctx);
            let mut total = gap * (cols.len().saturating_sub(1)) as f32;
            for (ci, track) in cols.iter().enumerate() {
                total += match track {
                    Track::Fixed(v) => *v,
                    _ => b
                        .children
                        .iter()
                        .skip(ci)
                        .step_by(cols.len())
                        .map(|c| natural_width(c, ctx))
                        .fold(0.0, f32::max),
                };
            }
            total
        }
        BoxType::Table => table_natural_width(b, ctx),
        _ => {
            // Block: widest block child, or widest inline run.
            let own_def_h = forced_h.or_else(|| definite_height_value(b, height_basis, ctx));
            let child_basis = own_def_h.map(|h| (h - extras_estimate_h(b, ctx)).max(0.0));
            let mut widest = 0.0f32;
            let mut run = 0.0f32;
            let mut run_has_content = false;
            let mut pending_space = 0.0f32;
            for child in &b.children {
                if child.is_out_of_flow() || child.box_type == BoxType::None {
                    continue;
                }
                if child.is_inline_level() {
                    if is_whitespace_text(child) {
                        if run_has_content {
                            pending_space = text_width(child, " ");
                        }
                        continue;
                    }
                    run += pending_space;
                    pending_space = 0.0;
                    run_has_content = true;
                    run += natural_width_hb(child, child_basis, None, ctx)
                        + margin_estimate(child, ctx);
                } else {
                    widest = widest.max(run);
                    run = 0.0;
                    run_has_content = false;
                    pending_space = 0.0;
                    widest = widest.max(
                        natural_width_hb(child, child_basis, None, ctx)
                            + margin_estimate(child, ctx),
                    );
                }
            }
            widest.max(run)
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
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    String::from(out.trim())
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
    let attr_w = b.attr("width").and_then(|w| eval(w, ctx.vw, b.styles.font_size, ctx));
    let attr_h = b.attr("height").and_then(|h| eval(h, ctx.vh, b.styles.font_size, ctx));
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
                (vb_w, vb_h)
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

fn calculate_layout(
    b: &mut LayoutBox,
    containing: &Dimensions,
    ctx: &Ctx,
    abs_cb: AbsCb,
    abs_pos: (f32, f32),
) {
    if b.box_type == BoxType::None {
        b.width = 0.0;
        b.height = 0.0;
        return;
    }
    resolve_edges(b, containing.width, ctx);

    // Relative/sticky offset (visual; flow position kept by parent).
    let mut rel_dx = 0.0f32;
    let mut rel_dy = 0.0f32;
    if matches!(b.styles.position, Position::Relative | Position::Sticky) {
        if let Some(l) = &b.styles.left {
            rel_dx = eval(l, containing.width, b.styles.font_size, ctx).unwrap_or(0.0);
        } else if let Some(r) = &b.styles.right {
            rel_dx = -eval(r, containing.width, b.styles.font_size, ctx).unwrap_or(0.0);
        }
        if let Some(t) = &b.styles.top {
            rel_dy = eval(t, containing.height.unwrap_or(0.0), b.styles.font_size, ctx).unwrap_or(0.0);
        } else if let Some(bot) = &b.styles.bottom {
            rel_dy = -eval(bot, containing.height.unwrap_or(0.0), b.styles.font_size, ctx).unwrap_or(0.0);
        }
    }
    b.visual_dx = rel_dx;
    b.visual_dy = rel_dy;
    let abs_pos = (abs_pos.0 + rel_dx, abs_pos.1 + rel_dy);

    // Width.
    let shrink = containing.shrink
        || b.is_out_of_flow()
        || b.styles.float != Float::None
        || matches!(b.box_type, BoxType::InlineBlock | BoxType::InlineFlex | BoxType::InlineGrid)
        || b.control.is_some()
        || b.svg.is_some()
        || matches!(b.tag.as_str(), "img" | "canvas" | "video" | "iframe" | "math");
    // Definite height known before width (aspect transfer and
    // intrinsic sizing of flex containers depend on it).
    let spec_height = containing
        .forced_height
        .or_else(|| specified_height(b, containing, ctx));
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
        }
    } else if let Some(spec) = specified_width(b, containing.width, ctx) {
        spec
    } else if b.box_type == BoxType::Table {
        // A table with auto width is fit-content (shrink-to-fit
        // capped by the available width; columns then shrink
        // in layout_table), never the full containing width.
        // table-layout:fixed may overflow its container.
        if b.styles.table_layout_fixed {
            natural_width(b, ctx) + extras_w(b)
        } else {
            (natural_width(b, ctx) + extras_w(b))
                .min(containing.width - b.margin.horizontal())
        }
    } else if b.text.is_some() {
        natural_width(b, ctx)
    } else if shrink {
        natural_width_hb(b, containing.height, spec_height, ctx)
            .min(containing.width - b.margin.horizontal())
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
    // no definite height to transfer from.
    if b.tag == "img" && spec_height.is_none() {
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
    width = clamp_width(b, width, containing.width, ctx);
    if width < extras_w(b) {
        width = extras_w(b);
    }
    b.width = width;
    b.content_width = (width - extras_w(b)).max(0.0);

    // Definite height, if any.
    let mut definite_height = spec_height;
    if definite_height.is_none() {
        if let Some(kw) = b.styles.height.as_ref().and_then(|h| sizing_keyword(h)) {
            definite_height = Some(match kw {
                SizingKw::MaxContent => natural_height(b, b.content_width, ctx),
                SizingKw::MinContent => {
                    natural_height(b, min_content_width(b, ctx), ctx)
                }
                SizingKw::FitContent(limit) => {
                    let max_c = natural_height(b, b.content_width, ctx);
                    let min_c = natural_height(b, min_content_width(b, ctx), ctx);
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
                        .unwrap_or(max_c),
                        None => containing
                            .height
                            .map(|h| h - b.margin.vertical())
                            .unwrap_or(max_c),
                    };
                    max_c.min(min_c.max(avail))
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
    if definite_height.is_none() && b.tag == "img" && b.styles.height.is_none() {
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
    {
        definite_height = Some(
            b.attr("height").and_then(|h| h.parse().ok()).unwrap_or(150.0) + extras_h(b),
        );
    }

    // A definite height is clamped by min/max-height before
    // children lay out, so percentage-height descendants resolve
    // against the used height (CSS2 10.7), not the specified one.
    if let Some(h) = definite_height {
        definite_height = Some(clamp_height(b, h, containing, ctx));
    }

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
        }
    } else {
        abs_cb
    };

    let content_height = if b.text.is_some() {
        b.styles.line_height(ctx)
    } else if b.control.is_some() && b.tag != "button" {
        control_content_height(b, ctx)
    } else if b.svg.is_some() || matches!(b.tag.as_str(), "img" | "canvas" | "video" | "iframe") {
        definite_height.map(|h| (h - extras_h(b)).max(0.0)).unwrap_or(0.0)
    } else if is_math_tag(&b.tag) {
        layout_math(b, definite_height, ctx, child_abs_cb, abs_pos)
    } else {
        match b.box_type {
            BoxType::Flex | BoxType::InlineFlex => {
                layout_flex(b, definite_height, ctx, child_abs_cb, abs_pos)
            }
            BoxType::Grid | BoxType::InlineGrid => {
                layout_grid(b, definite_height, ctx, child_abs_cb, abs_pos)
            }
            BoxType::Table => layout_table(b, definite_height, ctx, child_abs_cb, abs_pos),
            _ => layout_block_children(b, definite_height, ctx, child_abs_cb, abs_pos),
        }
    };

    let mut height = definite_height.unwrap_or(content_height + extras_h(b));
    if b.inline_decorated && definite_height.is_none() {
        // Inline box height is the font content height (plus
        // padding/border), independent of line-height; empty
        // fragments have no content height. Taller atomic
        // children still count.
        let mut content = 0.0f32;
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
                    + b.styles.font_size * 0.92;
                let shift = desired - base;
                if shift.abs() > 0.01 {
                    for child in &mut b.children {
                        child.y += shift;
                    }
                }
            }
        }
    }
    height = clamp_height(b, height, containing, ctx);
    b.height = height.max(0.0);
    b.content_height = (b.height - extras_h(b)).max(0.0);
    // Keep any wider scroll extent layout_block_children found
    // (e.g. a fixed-layout table overflowing its container).
    b.scroll_width = b.scroll_width.max(b.content_width);
    b.scroll_height = content_height.max(b.content_height);

    // Out-of-flow children (need final height for bottom offsets).
    let final_abs_cb = if positioned {
        AbsCb { height: (b.height - b.border.vertical()).max(0.0), ..child_abs_cb }
    } else {
        abs_cb
    };
    layout_out_of_flow(b, ctx, final_abs_cb, abs_pos);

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
        _ => b.styles.line_height(ctx),
    }
}

fn layout_out_of_flow(b: &mut LayoutBox, ctx: &Ctx, abs_cb: AbsCb, abs_pos: (f32, f32)) {
    for i in 0..b.children.len() {
        if !b.children[i].is_out_of_flow() || b.children[i].box_type == BoxType::None {
            continue;
        }
        let fixed = b.children[i].styles.position == Position::Fixed;
        let cb = if fixed {
            AbsCb { x: 0.0, y: 0.0, width: ctx.vw, height: ctx.vh }
        } else {
            abs_cb
        };
        // Provisional layout to learn size (shrink-to-fit).
        let dims = Dimensions::shrink(cb.width, Some(cb.height));
        // Position relative to parent border-box origin.
        let parent_abs = abs_pos;
        let child = &mut b.children[i];
        child.x = cb.x - parent_abs.0;
        child.y = cb.y - parent_abs.1;
        calculate_layout(child, &dims, ctx, cb, (cb.x, cb.y));
        // Now place by offsets. Both left+right with auto width
        // stretches (re-layout forced).
        let fs = child.styles.font_size;
        let left = child.styles.left.as_ref().and_then(|v| eval(v, cb.width, fs, ctx));
        let right = child.styles.right.as_ref().and_then(|v| eval(v, cb.width, fs, ctx));
        let top = child.styles.top.as_ref().and_then(|v| eval(v, cb.height, fs, ctx));
        let bottom = child.styles.bottom.as_ref().and_then(|v| eval(v, cb.height, fs, ctx));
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
                    };
                    calculate_layout(child, &dims2, ctx, cb, (cb.x, cb.y));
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
                    };
                    calculate_layout(child, &dims2, ctx, cb, (cb.x, cb.y));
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
        let static_x = child.static_pos
            .map(|(x, _)| x)
            .unwrap_or(b.border.left + b.padding.left);
        let static_y = child.static_pos
            .map(|(_, y)| y)
            .unwrap_or(b.border.top + b.padding.top);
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
}

// ---------------------------------------------------------------------
// Block + inline layout
// ---------------------------------------------------------------------

struct FloatBox {
    side: Float,
    /// Margin-box width.
    width: f32,
    /// Margin-box left edge, relative to content_x.
    x: f32,
    y_start: f32,
    y_end: f32,
}

/// Lay out children of a block container; returns content height.
fn layout_block_children(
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
    let child_height_basis = definite_height.map(|h| (h - extras_h(b)).max(0.0));
    let mut cursor = content_y;
    let mut prev_bottom_margin: Option<f32> = None;
    let mut floats: Vec<FloatBox> = Vec::new();
    // (start, end, top, last line top, height) of the inline run
    // immediately before the current position, for float anchoring.
    let mut prev_inline: Option<(usize, usize, f32, f32, f32)> = None;
    let mut i = 0usize;
    while i < b.children.len() {
        if b.children[i].box_type == BoxType::None {
            i += 1;
            continue;
        }
        if b.children[i].is_out_of_flow() {
            // Record static position at the current flow point.
            let gap = prev_bottom_margin.unwrap_or(0.0);
            b.children[i].static_pos = Some((content_x, cursor + gap));
            i += 1;
            continue;
        }
        // Floats: out of flow, anchored at the current cursor.
        if b.children[i].styles.float != Float::None {
            let side = b.children[i].styles.float;
            // A float after inline content anchors at the top of
            // the line box it occurs in, not below the whole run.
            let anchor_y = match prev_inline {
                Some((_, end, _, last_top, h)) if end == i && h > 0.0 => last_top,
                // After a block, the float's top margin edge
                // sits below the block's bottom margin.
                _ => cursor + prev_bottom_margin.unwrap_or(0.0),
            };
            let dims = Dimensions::shrink(content_w, child_height_basis);
            let child_abs = (abs_pos.0 + content_x, abs_pos.1 + anchor_y);
            let child = &mut b.children[i];
            child.x = content_x;
            child.y = anchor_y;
            calculate_layout(child, &dims, ctx, abs_cb, child_abs);
            let fw = child.width + child.margin.horizontal();
            let fh = child.height + child.margin.vertical();
            // Placement: as high as possible, then as far to
            // its side as possible, without overlapping earlier
            // floats. Top may not be above an earlier float's
            // top, the current cursor, or cleared floats' bottoms.
            let mut y0 = anchor_y;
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
                    if fy < f.y_end && fy + fh > f.y_start {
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
                if fw <= right_bound - left_bound + 0.5
                    || fy == *candidates.last().unwrap()
                {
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
            floats.push(FloatBox {
                side,
                width: fw,
                x: fx,
                y_start: fy,
                y_end: fy + fh,
            });
            i += 1;
            if let Some((start, end, top, _, old_h)) = prev_inline.take() {
                if end + 1 == i && old_h > 0.0 {
                    let (new_h, last_top) = layout_inline_run(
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
                    );
                    cursor += new_h - old_h;
                    prev_inline = Some((start, end, top, last_top, new_h));
                }
            }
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
            // A preceding block's bottom margin applies before
            // the line box (it does not collapse with inline
            // content).
            let run_top = cursor + prev_bottom_margin.unwrap_or(0.0);
            let (run_height, last_line_top) = layout_inline_run(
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
            );
            prev_inline = Some((start, i, run_top, last_line_top, run_height));
            if run_height > 0.0 {
                cursor = run_top + run_height;
                prev_bottom_margin = Some(0.0);
            }
            continue;
        }
        // Block-level child.
        if !b.children[i].styles.clear.is_empty() && b.children[i].styles.clear != "none" {
            let clear = b.children[i].styles.clear.clone();
            for f in &floats {
                if clear == "both"
                    || (clear == "left" && f.side == Float::Left)
                    || (clear == "right" && f.side == Float::Right)
                {
                    cursor = cursor.max(f.y_end);
                }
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
            let empty = child.text.is_none()
                && !establishes_bfc(child)
                && (child.styles.clear.is_empty() || child.styles.clear == "none")
                && child
                    .styles
                    .height
                    .as_ref()
                    .map(|h| eval(h, content_w, child.styles.font_size, ctx).unwrap_or(1.0) == 0.0)
                    .unwrap_or(true)
                && child
                    .styles
                    .min_height
                    .as_ref()
                    .map(|h| eval(h, content_w, child.styles.font_size, ctx).unwrap_or(1.0) == 0.0)
                    .unwrap_or(true)
                && edge_is_zero(&child.styles.padding[0], content_w, child.styles.font_size, ctx)
                && edge_is_zero(&child.styles.padding[2], content_w, child.styles.font_size, ctx)
                && edge_is_zero(&child.styles.border_width[0], content_w, child.styles.font_size, ctx)
                && edge_is_zero(&child.styles.border_width[2], content_w, child.styles.font_size, ctx)
                && child.children.iter().all(|c| {
                    c.box_type == BoxType::None
                        || c.is_out_of_flow()
                        || (c.text.as_deref().map(|t| t.trim().is_empty()).unwrap_or(false))
                });
            if empty && (prev_bottom_margin.is_some() || !parent_collapses_top) {
                let mt = child_margin_top_estimate(child, content_w, ctx);
                let mb = if child.styles.margin[2].trim().eq_ignore_ascii_case("auto") {
                    0.0
                } else {
                    eval(&child.styles.margin[2], content_w, child.styles.font_size, ctx)
                        .unwrap_or(0.0)
                };
                let combined = collapse_margins(
                    collapse_margins(prev_bottom_margin.unwrap_or(0.0), mt),
                    mb,
                );
                let dims = Dimensions::child(content_w, child_height_basis);
                let child = &mut b.children[i];
                child.x = content_x;
                child.y = cursor + combined;
                let child_abs = (abs_pos.0 + child.x, abs_pos.1 + child.y);
                calculate_layout(child, &dims, ctx, abs_cb, child_abs);
                child.x = content_x + child.margin.left;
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
                let y = cursor + prev_bottom_margin.unwrap_or(0.0);
                bfc_left = 0.0;
                bfc_right = 0.0;
                let mut overlap_bottom: Option<f32> = None;
                for f in &floats {
                    if y >= f.y_start && y < f.y_end {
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
                if bfc_left + bfc_right <= 0.0 {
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
                let specified_w = definite_width_value(child, Some(content_w), ctx)
                    .or_else(|| {
                        child.styles.width.as_ref().and_then(|raw| {
                            sizing_keyword(raw).map(|kw| match kw {
                                SizingKw::MinContent => min_content_width(child, ctx),
                                _ => natural_width(child, ctx),
                            })
                        })
                    });
                let gap_left = bfc_left;
                let gap_right = content_w - bfc_right;
                let x_cand = gap_left.max(margin_l);
                let cannot_fit = match specified_w {
                    Some(w) => {
                        // Border box must fit in the gap; an
                        // over-constrained margin-right is ignored.
                        x_cand + w > gap_right + 0.5
                            || min_w.map(|m| m > avail + 0.5).unwrap_or(false)
                    }
                    None => {
                        let w_beside = gap_right - x_cand - margin_r;
                        let w_equation = avail - margin_l - margin_r;
                        w_beside <= extras + 0.5
                            || (margin_l + margin_r < 0.0 && w_equation > avail + 0.5)
                            || min_w.map(|m| m > w_beside + 0.5).unwrap_or(false)
                            || min_content_width_raw(child, None, None, ctx) > w_beside + 0.5
                    }
                };
                if !cannot_fit {
                    bfc_x_offset = Some(x_cand);
                    // calculate_layout fills dims.width - margins;
                    // choose dims so the filled width is w_beside.
                    bfc_dims_w = Some(avail + margin_l.min(gap_left));
                    break;
                }
                // Push below the shallowest overlapping float and
                // retry (another float may still be beside us).
                match overlap_bottom {
                    Some(bottom) if bottom > cursor => {
                        cursor = bottom - prev_bottom_margin.unwrap_or(0.0);
                    }
                    _ => break,
                }
            }
        }
        let avail_w = (content_w - bfc_left - bfc_right).max(0.0);
        let dims = Dimensions::child(bfc_dims_w.unwrap_or(avail_w), child_height_basis);
        let parent_collapse_top = !establishes_bfc(b)
            && b.border.top == 0.0 && b.padding.top == 0.0;
        let child = &mut b.children[i];
        // Margin collapsing between block siblings; first child
        // collapses through the parent when nothing separates
        // them (no border/padding/BFC on the parent).
        let collapse_through_top = prev_bottom_margin.is_none()
            && parent_collapse_top;
        let gap = match prev_bottom_margin {
            Some(prev) => collapse_margins(
                prev, effective_margin_top(child, content_w, ctx)),
            None if collapse_through_top => 0.0,
            None => effective_margin_top(child, content_w, ctx),
        };
        child.y = cursor + gap;
        child.x = content_x + bfc_x_offset.unwrap_or(bfc_left);
        let child_abs = (abs_pos.0 + child.x, abs_pos.1 + child.y);
        calculate_layout(child, &dims, ctx, abs_cb, child_abs);
        // Horizontal placement incl. auto margins / specified width.
        let leftover = avail_w - child.width - child.margin.horizontal();
        let mut x = match bfc_x_offset {
            Some(off) => content_x + off,
            None => content_x + bfc_left + child.margin.left,
        };
        if leftover > 0.0 {
            if child.margin_auto_left && child.margin_auto_right {
                x += leftover / 2.0;
            } else if child.margin_auto_left {
                x += leftover;
            }
        }
        child.x = x;
        cursor = child.y + child.height;
        prev_bottom_margin = Some(
            effective_margin_bottom(child, content_w, ctx));
        prev_inline = None;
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
    // Floats contribute if the container establishes containment
    // (overflow != visible) — approx for clearfix-less pages too
    // when the box would otherwise be empty.
    if establishes_bfc(b) || content_height <= 0.0 {
        for f in &floats {
            content_height = content_height.max(f.y_end - content_y);
        }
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

/// CSS margin collapsing: largest positive plus most negative.
fn collapse_margins(a: f32, b: f32) -> f32 {
    a.max(b).max(0.0) + a.min(b).min(0.0)
}

fn establishes_bfc(b: &LayoutBox) -> bool {
    b.styles.flow_root
        || matches!(b.styles.overflow_y, Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
        || matches!(b.styles.overflow_x, Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
        || b.styles.float != Float::None
        || matches!(b.styles.position, Position::Absolute | Position::Fixed)
        || matches!(b.box_type, BoxType::InlineBlock | BoxType::Flex
            | BoxType::InlineFlex | BoxType::Grid | BoxType::InlineGrid
            | BoxType::Table)
}

fn edge_is_zero(raw: &str, containing_width: f32, fs: f32, ctx: &Ctx) -> bool {
    eval(raw, containing_width, fs, ctx).map(|v| v == 0.0).unwrap_or(true)
}

/// Effective top margin after parent/first-child collapsing.
fn effective_margin_top(child: &LayoutBox, containing_width: f32, ctx: &Ctx) -> f32 {
    let own = child_margin_top_estimate(child, containing_width, ctx);
    if establishes_bfc(child)
        || !edge_is_zero(&child.styles.padding[0], containing_width,
            child.styles.font_size, ctx)
        || !edge_is_zero(&child.styles.border_width[0], containing_width,
            child.styles.font_size, ctx)
    {
        return own;
    }
    for c in &child.children {
        if c.box_type == BoxType::None || c.is_out_of_flow()
            || c.styles.float != Float::None
        {
            continue;
        }
        if c.is_inline_level() {
            return own;
        }
        return collapse_margins(own,
            effective_margin_top(c, containing_width, ctx));
    }
    own
}

fn effective_margin_bottom(child: &LayoutBox, containing_width: f32, ctx: &Ctx) -> f32 {
    let own = if child.styles.margin[2].trim().eq_ignore_ascii_case("auto") {
        0.0
    } else {
        eval(&child.styles.margin[2], containing_width,
            child.styles.font_size, ctx).unwrap_or(0.0)
    };
    if establishes_bfc(child) || child.styles.height.is_some()
        || !edge_is_zero(&child.styles.padding[2], containing_width,
            child.styles.font_size, ctx)
        || !edge_is_zero(&child.styles.border_width[2], containing_width,
            child.styles.font_size, ctx)
    {
        return own;
    }
    for c in child.children.iter().rev() {
        if c.box_type == BoxType::None || c.is_out_of_flow()
            || c.styles.float != Float::None
        {
            continue;
        }
        if c.is_inline_level() {
            return own;
        }
        return collapse_margins(own,
            effective_margin_bottom(c, containing_width, ctx));
    }
    own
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
            WhiteSpace::Nowrap => {
                let collapsed = collapse_ws_preserve_edges(&text);
                if !collapsed.is_empty() {
                    out.push(clone_text_box(&child, &collapsed));
                }
            }
            WhiteSpace::Normal => {
                // Words and single-space separators. Edge spaces
                // matter when the text node sits next to an inline
                // element ("Score: <span>0</span> | Reach"): emit
                // them as space atoms; line layout trims them at
                // line edges.
                if text.starts_with(|c: char| c.is_whitespace())
                    && text.chars().any(|c| !c.is_whitespace())
                {
                    out.push(clone_text_box(&child, " "));
                }
                let mut word = String::new();
                let mut pending_space = false;
                let mut first = true;
                for ch in text.chars() {
                    if ch.is_whitespace() {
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
            && matches!(atom.styles.white_space, WhiteSpace::Normal);
        if is_space
            && deduped.last().map(|a: &LayoutBox| {
                a.text.as_deref() == Some(" ")
                    && matches!(a.styles.white_space,
                        WhiteSpace::Normal)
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
        if ch.is_whitespace() {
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
    styles.background_gradient = None;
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
}

fn clone_text_box(src: &LayoutBox, text: &str) -> LayoutBox {
    let mut styles = src.styles.clone();
    sanitize_text_styles(&mut styles);
    let mut atom = LayoutBox::new(&src.tag, BoxType::Inline, styles, "");
    atom.dom_path = src.dom_path.clone();
    atom.is_link = src.is_link;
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
        return child.styles.font_size * 0.92;
    }
    if child.inline_decorated {
        if child.height <= child.border.vertical()
            + child.padding.vertical() + 0.5
        {
            return child.height;
        }
        return child.border.top + child.padding.top
            + child.styles.font_size * 0.92;
    }
    first_baseline(child, ctx)
        .unwrap_or(child.height + child.margin.bottom)
}

/// Ascent/descent of an atom around the line baseline,
/// including half-leading for text and decorated inline boxes.
fn atom_ascent_descent(child: &LayoutBox, ctx: &Ctx) -> (f32, f32) {
    let font = child.styles.font_size;
    let lh = child.styles.line_height(ctx);
    let half_leading = (lh - font * 1.2) / 2.0;
    if child.text.is_some() {
        let ascent = half_leading + font * 0.92;
        (ascent, lh - ascent)
    } else if child.inline_decorated {
        if child.height <= child.border.vertical()
            + child.padding.vertical() + 0.5
        {
            // Empty fragment: line box is its border box.
            (child.height, 0.0)
        } else {
            // Font content, or taller atomic content, whichever
            // reaches further from the baseline. Padding/border
            // of the inline box do not grow the line box.
            let offset = atom_baseline_offset(child, ctx);
            let content_ascent =
                offset - child.border.top - child.padding.top;
            let content_descent = child.height
                - child.border.bottom
                - child.padding.bottom
                - offset;
            let ascent = (half_leading + font * 0.92).max(content_ascent);
            let descent = (lh - half_leading - font * 0.92)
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
) -> (f32, f32) {
    // First lay out every atom (shrink-to-fit).
    for i in start..end {
        let child = &mut b.children[i];
        if child.tag == "br" {
            child.width = 0.0;
            child.height = child.styles.line_height(ctx);
            child.content_width = 0.0;
            child.content_height = child.height;
            continue;
        }
        let dims = Dimensions::shrink(content_w, height_basis);
        child.x = content_x;
        child.y = top;
        calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + top));
    }
    let align = b.styles.text_align;
    let nowrap = matches!(b.styles.white_space, WhiteSpace::Nowrap | WhiteSpace::Pre);
    // Build lines: Vec of (atom indices, width, height).
    let mut lines: Vec<(Vec<usize>, f32, f32)> = Vec::new();
    let mut line: Vec<usize> = Vec::new();
    let mut line_w = 0.0f32;
    let mut line_h = 0.0f32;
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
        (left, (content_w - left - right).max(10.0))
    };
    let mut i = start;
    while i < end {
        let child = &b.children[i];
        if child.tag == "br" {
            lines.push((core::mem::take(&mut line), line_w, line_h.max(child.height)));
            line_w = 0.0;
            line_h = 0.0;
            y += lines.last().map(|l| l.2).unwrap_or(0.0);
            i += 1;
            continue;
        }
        let is_space = child.text.as_deref() == Some(" ");
        let atom_w = child.width + child.margin.horizontal();
        let (_, avail_w) = avail(y, floats);
        if !nowrap
            && !line.is_empty()
            && !is_space
            && line_w + atom_w > avail_w + 0.5
        {
            // Wrap before this atom.
            lines.push((core::mem::take(&mut line), line_w, line_h));
            y += line_h;
            line_w = 0.0;
            line_h = 0.0;
            continue; // retry atom on the new line
        }
        if line.is_empty() && is_space {
            // Trim leading space.
            b.children[i].width = 0.0;
            i += 1;
            continue;
        }
        line_w += atom_w;
        line_h = line_h.max(child.height + child.margin.vertical());
        line.push(i);
        i += 1;
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push((line, line_w, line_h));
    }
    // Place lines.
    let mut cursor_y = top;
    let mut total_h = 0.0f32;
    let mut last_line_top = top;
    let line_count = lines.len();
    for (li, (atoms, width, _line_h)) in lines.into_iter().enumerate() {
        // Trim trailing space width.
        let mut width = width;
        if let Some(&last) = atoms.last() {
            if b.children[last].text.as_deref() == Some(" ") {
                width -= b.children[last].width;
            }
        }
        let has_content = atoms.iter().any(|&a| {
            b.children[a].text.as_deref() != Some(" ") && b.children[a].tag != "br"
        });
        // Baseline geometry: strut from the container font,
        // each atom's ascent/descent around the baseline.
        // Half-leading is measured from the normal line
        // height (1.2em), matching where glyphs paint.
        let strut_ascent = (b.styles.line_height(ctx)
            - b.styles.font_size * 1.2)
            / 2.0
            + b.styles.font_size * 0.92;
        let strut_descent = b.styles.line_height(ctx) - strut_ascent;
        let mut max_ascent = strut_ascent;
        let mut max_descent = strut_descent;
        let mut top_bottom_h = 0.0f32;
        for &a in &atoms {
            let child = &b.children[a];
            if child.text.as_deref() == Some(" ") || child.tag == "br" {
                continue;
            }
            match child.styles.vertical_align {
                VerticalAlign::Baseline | VerticalAlign::Sub
                | VerticalAlign::Super => {
                    let (asc, desc) = atom_ascent_descent(child, ctx);
                    max_ascent = max_ascent.max(asc + child.margin.top);
                    max_descent = max_descent.max(desc + child.margin.bottom);
                }
                _ => {
                    top_bottom_h = top_bottom_h
                        .max(child.height + child.margin.vertical());
                }
            }
        }
        let height = if has_content {
            (max_ascent + max_descent).max(top_bottom_h)
        } else {
            0.0
        };
        let line_baseline = max_ascent;
        let (float_left, avail_w) = avail(cursor_y, floats);
        let leftover = (avail_w - width).max(0.0);
        let rtl = b.styles.direction_rtl;
        let mut x = content_x + float_left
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
        let space_count = atoms
            .iter()
            .filter(|&&a| b.children[a].text.as_deref() == Some(" "))
            .count();
        let justify_extra = if align == TextAlign::Justify && li + 1 < line_count && space_count > 0 {
            leftover / space_count as f32
        } else {
            0.0
        };
        // Atom-level bidi: reorder this line's atoms into
        // visual order (per-atom approximation across inline
        // boundaries), then place left-to-right. In an RTL
        // paragraph this puts the first logical atom at the
        // right; embedded LTR atoms keep their order.
        let visual_atoms: Vec<usize> = if b.styles.bidi_override {
            if rtl {
                atoms.iter().rev().copied().collect()
            } else {
                atoms.clone()
            }
        } else {
            let classes: Vec<u8> = atoms
                .iter()
                .map(|&a| {
                    let child = &b.children[a];
                    match &child.text {
                        Some(t) => crate::drivers::vesa::bidi::atom_class(t),
                        None => crate::drivers::vesa::bidi::atom_class(&box_text(child)),
                    }
                })
                .collect();
            crate::drivers::vesa::bidi::visual_atom_order(&classes, rtl)
                .into_iter()
                .map(|i| atoms[i])
                .collect()
        };
        for &a in &visual_atoms {
            let child = &mut b.children[a];
            let atom_w = child.width + child.margin.horizontal();
            child.x = x + child.margin.left;
            // Vertical alignment within the line.
            let child_h = child.height + child.margin.vertical();
            // Baseline alignment: margin-top is already part
            // of the atom's ascent; other alignments position
            // the margin box, so border top adds margin-top.
            child.y = cursor_y
                + match child.styles.vertical_align {
                    VerticalAlign::Top | VerticalAlign::TextTop => {
                        child.margin.top
                    }
                    VerticalAlign::Bottom | VerticalAlign::TextBottom => {
                        height - child_h + child.margin.top
                    }
                    VerticalAlign::Middle => {
                        (height - child_h) / 2.0 + child.margin.top
                    }
                    VerticalAlign::Sub => {
                        line_baseline - atom_baseline_offset(child, ctx)
                            + child.styles.font_size * 0.15
                    }
                    VerticalAlign::Super => {
                        line_baseline - atom_baseline_offset(child, ctx)
                            - child.styles.font_size * 0.35
                    }
                    VerticalAlign::Baseline => {
                        line_baseline - atom_baseline_offset(child, ctx)
                    }
                };
            x += atom_w;
            if child.text.as_deref() == Some(" ") {
                x += justify_extra;
            }
        }
        if height > 0.0 {
            last_line_top = cursor_y;
        }
        cursor_y += height;
        total_h += height;
    }
    (total_h, last_line_top)
}

// ---------------------------------------------------------------------
// Flex layout
// ---------------------------------------------------------------------

/// First baseline offset from the border-box top, if the box
/// has in-flow text content. Synthesized baseline (bottom
/// margin edge) is the caller's fallback.
fn first_baseline(b: &LayoutBox, ctx: &Ctx) -> Option<f32> {
    if b.text.is_some() {
        if is_whitespace_text(b) {
            return None;
        }
        return Some(b.styles.font_size * 0.92);
    }
    let mut best: Option<(f32, f32, f32)> = None; // (y, x, baseline)
    for child in &b.children {
        if child.box_type == BoxType::None || child.is_out_of_flow() {
            continue;
        }
        if let Some(base) = first_baseline(child, ctx) {
            let cand = (child.y, child.x, child.y + base);
            if best.map(|(y, x, _)| cand.0 < y - 0.5 || ((cand.0 - y).abs() <= 0.5 && cand.1 < x)).unwrap_or(true) {
                best = Some(cand);
            }
        }
    }
    best.map(|(_, _, base)| base)
}

/// Baseline offset from the margin-box top for flex alignment.
fn flex_item_baseline(child: &LayoutBox, ctx: &Ctx) -> f32 {
    let base = first_baseline(child, ctx)
        .unwrap_or(child.height + child.margin.bottom);
    child.margin.top + base
}

fn layout_flex(
    b: &mut LayoutBox,
    definite_height: Option<f32>,
    ctx: &Ctx,
    abs_cb: AbsCb,
    abs_pos: (f32, f32),
) -> f32 {
    split_text_children(b);
    // Anonymous text runs become flex items: merge consecutive text
    // atoms into one item box so words don't become separate items.
    merge_text_items(b);
    // Flex items are blockified (inline -> block), including
    // ::before/::after generated boxes.
    for child in &mut b.children {
        if child.box_type == BoxType::Inline && child.text.is_none() {
            child.box_type = BoxType::Block;
            child.inline_decorated = false;
            child.styles.display = BoxType::Block;
        }
    }
    let content_x = b.border.left + b.padding.left;
    let content_y = b.border.top + b.padding.top;
    let content_w = b.content_width;
    let content_h_def = definite_height.map(|h| (h - extras_h(b)).max(0.0));
    // Map flex-direction through writing-mode/direction to a
    // physical (row?, reverse?) pair.
    let (row, reverse) = {
        use FlexDirection::*;
        use WritingMode::*;
        let rtl = b.styles.direction_rtl;
        match (b.styles.writing_mode, b.styles.flex_direction) {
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
            // sideways-rl: inline top-to-bottom, block
            // right-to-left; sideways-lr: inline
            // bottom-to-top, block left-to-right.
            (SidewaysRl, Row) => (false, rtl),
            (SidewaysRl, RowReverse) => (false, !rtl),
            (SidewaysRl, Column) => (true, true),
            (SidewaysRl, ColumnReverse) => (true, false),
            (SidewaysLr, Row) => (false, !rtl),
            (SidewaysLr, RowReverse) => (false, rtl),
            (SidewaysLr, Column) => (true, false),
            (SidewaysLr, ColumnReverse) => (true, true),
        }
    };
    // Cross-start side: for a row flex container it is the
    // block-start side, for column the inline-start side.
    // cross_start_is_end says that side is the physical
    // cross-end (right when the cross axis is horizontal,
    // bottom when vertical) — e.g. vertical-rl row containers
    // stack lines right-to-left. wrap-reverse swaps it again
    // (applied where lines/items are placed below).
    let cross_start_is_end = {
        use FlexDirection::*;
        use WritingMode::*;
        let rtl = b.styles.direction_rtl;
        match (b.styles.writing_mode, b.styles.flex_direction) {
            (HorizontalTb, Row | RowReverse) => false,
            (HorizontalTb, Column | ColumnReverse) => rtl,
            (VerticalRl | SidewaysRl, Row | RowReverse) => true,
            (VerticalLr | SidewaysLr, Row | RowReverse) => false,
            (VerticalRl | VerticalLr | SidewaysRl, Column | ColumnReverse) => rtl,
            (SidewaysLr, Column | ColumnReverse) => !rtl,
        }
    };
    // Gaps follow the logical axes, not the physical ones:
    // column-gap separates items along the inline axis
    // (between items in a row container, between lines in a
    // column container), row-gap along the block axis.
    // Percentage bases are the inline/block content sizes.
    let (inline_size, block_size) =
        if b.styles.writing_mode == WritingMode::HorizontalTb {
            (content_w, content_h_def.unwrap_or(0.0))
        } else {
            (content_h_def.unwrap_or(0.0), content_w)
        };
    let logical_row = matches!(
        b.styles.flex_direction,
        FlexDirection::Row | FlexDirection::RowReverse
    );
    let (main_gap, cross_gap) = if logical_row {
        (
            gap_value(&b.styles.column_gap, b, inline_size, ctx),
            gap_value(&b.styles.row_gap, b, block_size, ctx),
        )
    } else {
        (
            gap_value(&b.styles.row_gap, b, block_size, ctx),
            gap_value(&b.styles.column_gap, b, inline_size, ctx),
        )
    };
    // Item indices in order-modified document order.
    let mut items: Vec<usize> = (0..b.children.len())
        .filter(|&i| b.children[i].box_type != BoxType::None && !b.children[i].is_out_of_flow())
        .collect();
    items.sort_by_key(|&i| b.children[i].styles.order);
    if items.is_empty() {
        return 0.0;
    }
    // Column wrap also wraps against a definite max-height
    // when height is auto.
    let wrap_main_h = content_h_def.or_else(|| {
        if !row {
            // min-height definite main size for column flex.
            let min_h = b.styles.min_height.as_ref().and_then(|raw| {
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
            });
            if min_h.is_some() {
                return min_h;
            }
        }
        if !row && b.styles.flex_wrap {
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
        } else {
            None
        }
    });
    let container_main = if row { content_w } else { wrap_main_h.unwrap_or(f32::INFINITY) };
    // A definite min-height makes the used cross/main size at
    // least that large (stretch and percentage descendants see
    // a definite size).
    let min_h_def = b.styles.min_height.as_ref().and_then(|raw| {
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
    });
    let container_cross = if row {
        match (content_h_def, min_h_def) {
            (Some(h), Some(m)) => Some(h.max(m)),
            (h, m) => h.or(m),
        }
    } else {
        Some(content_w)
    };

    // Hypothetical main sizes: flex base size clamped by the
    // item's min/max main size (automatic minimum included).
    let mut hypo: Vec<f32> = Vec::new(); // border-box main size
    let mut bases: Vec<f32> = Vec::new(); // flex base sizes (unclamped)
    let mut floors: Vec<f32> = Vec::new();
    let mut ceils: Vec<f32> = Vec::new();
    for &i in &items {
        let child = &b.children[i];
        let basis = flex_basis_size(child, b, row, container_main, content_w, content_h_def, ctx);
        let floor = flex_main_floor(child, b, row, content_w, content_h_def, ctx);
        let ceil = flex_main_max_explicit(child, row, content_w, content_h_def, ctx)
            .unwrap_or(f32::INFINITY)
            .max(floor);
        floors.push(floor);
        ceils.push(ceil);
        bases.push(basis);
        hypo.push(basis.clamp(floor, ceil));
    }
    // Break into lines (wrap only when main size is definite).
    let mut lines: Vec<Vec<usize>> = Vec::new(); // positions into items
    let mut cur: Vec<usize> = Vec::new();
    let mut cur_main = 0.0f32;
    for (pos, &i) in items.iter().enumerate() {
        let m = hypo[pos] + main_margins(&b.children[i], row, ctx);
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
    if !cur.is_empty() {
        lines.push(cur);
    }
    // flex-wrap: balance — repartition into the same number of
    // lines minimising the longest line (then variance), so
    // lines come out as equal as possible instead of greedy
    // full-then-short.
    if b.styles.flex_wrap_balance
        && lines.len() > 1
        && items.len() <= 64
        && container_main.is_finite()
    {
        let n = items.len();
        let k = lines.len();
        let size: Vec<f32> = (0..n)
            .map(|pos| hypo[pos] + main_margins(&b.children[items[pos]], row, ctx))
            .collect();
        let group_len = |from: usize, to: usize| -> f32 {
            // items [from, to)
            size[from..to].iter().sum::<f32>()
                + main_gap * (to - from).saturating_sub(1) as f32
        };
        // dp[g][i] = (max line, sum of squares, prev index)
        let inf = (f32::INFINITY, f32::INFINITY, usize::MAX);
        let mut dp: Vec<Vec<(f32, f32, usize)>> = vec![vec![inf; n + 1]; k + 1];
        dp[0][0] = (0.0, 0.0, 0);
        for g in 1..=k {
            for i in g..=n {
                let mut best = inf;
                for j in (g - 1)..i {
                    if dp[g - 1][j].0.is_infinite() {
                        continue;
                    }
                    let len = group_len(j, i);
                    let cand = (
                        dp[g - 1][j].0.max(len),
                        dp[g - 1][j].1 + len * len,
                        j,
                    );
                    if cand.0 < best.0 - 0.01
                        || ((cand.0 - best.0).abs() <= 0.01 && cand.1 < best.1)
                    {
                        best = cand;
                    }
                }
                dp[g][i] = best;
            }
        }
        if dp[k][n].0.is_finite() {
            let mut bounds: Vec<usize> = vec![n];
            let mut i = n;
            for g in (1..=k).rev() {
                i = dp[g][i].2;
                bounds.push(i);
            }
            bounds.reverse();
            let mut balanced: Vec<Vec<usize>> = Vec::new();
            for w in bounds.windows(2) {
                balanced.push((w[0]..w[1]).collect());
            }
            if balanced.len() == k && balanced.iter().all(|l| !l.is_empty()) {
                lines = balanced;
            }
        }
    }

    // Resolve flexible lengths + lay out items; collect line cross.
    let mut line_cross: Vec<f32> = Vec::new();
    let mut line_baseline: Vec<Option<f32>> = Vec::new();
    let mut line_main_used: Vec<f32> = Vec::new();
    for line in &lines {
        let gaps = main_gap * (line.len().saturating_sub(1)) as f32;
        let margins: f32 = line.iter().map(|&p| main_margins(&b.children[items[p]], row, ctx)).sum();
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
                    let target = bases[p] + distributable * factor / total_factor;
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
            let size = clamp_main(&b.children[i], sizes[k], row, content_w, content_h_def, ctx);
            used += size;
            let dims = if row {
                Dimensions {
                    width: content_w,
                    height: content_h_def,
                    forced_width: Some(size),
                    forced_height: None,
                    shrink: true,
                }
            } else {
                // Column: cross = width. Stretch is applied at
                // placement time against the line's cross size
                // (not the container width, which is wrong for
                // multi-line column wrap).
                let forced_w = None;
                Dimensions {
                    width: content_w,
                    height: content_h_def,
                    forced_width: forced_w,
                    forced_height: if container_main.is_finite()
                        || flex_main_size_definite(&b.children[i], container_main)
                    {
                        Some(size)
                    } else {
                        None
                    },
                    shrink: true,
                }
            };
            let child = &mut b.children[i];
            child.x = content_x;
            child.y = content_y;
            calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + content_y));
            let child_cross = if row {
                child.height + child.margin.vertical()
            } else {
                child.width + child.margin.horizontal()
            };
            cross = cross.max(child_cross);
        }
        // Baseline-aligned items (row flex): the line cross size
        // must fit the largest ascent plus the largest descent.
        let mut baseline_max: Option<f32> = None;
        if row {
            let mut descent_max = 0.0f32;
            for &p in line {
                let i = items[p];
                let align = resolve_align(&b.children[i], b.children[i].styles.align_self.unwrap_or(b.styles.align_items), row);
                if align == Align::Baseline {
                    let child = &b.children[i];
                    let base = flex_item_baseline(child, ctx);
                    let child_cross = child.height + child.margin.vertical();
                    baseline_max = Some(baseline_max.map(|m: f32| m.max(base)).unwrap_or(base));
                    descent_max = descent_max.max(child_cross - base);
                }
            }
            if let Some(base) = baseline_max {
                cross = cross.max(base + descent_max);
            }
        }
        line_baseline.push(baseline_max);
        line_cross.push(cross);
        line_main_used.push(used);
    }

    // Cross-axis distribution of lines (align-content) when the
    // container cross size is definite and there are several lines,
    // or a single line that should stretch to the container.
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
        if lines.len() == 1 && total_cross <= cc {
            line_cross[0] = line_cross[0].max(cc);
        } else if !align_content_safe_overflow {
            let align_content = match b.styles.align_content {
                Justify::FlexStart => Justify::Start,
                Justify::FlexEnd => Justify::End,
                Justify::Start if wrap_reverse => Justify::End,
                Justify::End if wrap_reverse => Justify::Start,
                Justify::Left if !row => {
                    if cross_reverse { Justify::End } else { Justify::Start }
                }
                Justify::Right if !row => {
                    if cross_reverse { Justify::Start } else { Justify::End }
                }
                Justify::Left | Justify::Right => {
                    if wrap_reverse { Justify::End } else { Justify::Start }
                }
                other => other,
            };
            if align_content == Justify::Stretch && cc > total_cross && lines.len() > 1 {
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
        Justify::Left if row => {
            if reverse { Justify::End } else { Justify::Start }
        }
        Justify::Right if row => {
            if reverse { Justify::Start } else { Justify::End }
        }
        Justify::Left | Justify::Right => {
            if direction_reverse { Justify::End } else { Justify::Start }
        }
        other => other,
    };
    // Place items.
    for (li, line) in lines.iter().enumerate() {
        let used = line_main_used[li];
        // Safe justify-content: on overflow align as logical
        // start, overflowing only past the logical end.
        let justify = if b.styles.justify_content_safe
            && container_main.is_finite()
            && used > container_main
        {
            if direction_reverse { Justify::End } else { Justify::Start }
        } else {
            justify
        };
        let (mut main_pos, extra_gap) = if container_main.is_finite() {
            distribute(justify, container_main - used, line.len())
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
        let auto_share = if auto_count > 0 && container_main.is_finite() {
            main_pos = 0.0;
            (container_main - used).max(0.0) / auto_count as f32
        } else {
            0.0
        };
        let extra_gap = if auto_count > 0 { 0.0 } else { extra_gap };
        for &p in line {
            let i = items[p];
            let align = resolve_flex_align(
                &b.children[i],
                b.children[i].styles.align_self.unwrap_or(b.styles.align_items),
                row,
                cross_reverse,
                cross_start_is_end,
            );
            let align_safe = if b.children[i].styles.align_self.is_some() {
                b.children[i].styles.align_self_safe
            } else {
                b.styles.align_items_safe
            };
            // Stretch on the cross axis (row flex): re-layout with
            // forced height when the item has no specified height.
            if row
                && align == Align::Stretch
                && b.children[i].styles.height.is_none()
                && !b.children[i].margin_auto_top
                && !b.children[i].margin_auto_bottom
            {
                let target = (line_cross[li] - b.children[i].margin.vertical()).max(0.0);
                if (target - b.children[i].height).abs() > 0.5 {
                    let dims = Dimensions {
                        width: content_w,
                        height: content_h_def,
                        forced_width: Some(b.children[i].width),
                        forced_height: Some(target),
                        shrink: true,
                    };
                    let child = &mut b.children[i];
                    calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + content_y));
                }
            }
            if !row
                && align == Align::Stretch
                && b.children[i].styles.width.is_none()
                && !b.children[i].margin_auto_left
                && !b.children[i].margin_auto_right
            {
                let aspect_definite_h = intrinsic_ratio(&b.children[i], ctx).is_some()
                    && (b.children[i].styles.height.is_some()
                        || b.children[i].styles.flex_basis.is_some());
                if !aspect_definite_h {
                    let target =
                        (line_cross[li] - b.children[i].margin.horizontal()).max(0.0);
                    if (target - b.children[i].width).abs() > 0.5 {
                        let dims = Dimensions {
                            width: content_w,
                            height: content_h_def,
                            forced_width: Some(target),
                            forced_height: Some(b.children[i].height),
                            shrink: true,
                        };
                        let child = &mut b.children[i];
                        calculate_layout(
                            child,
                            &dims,
                            ctx,
                            abs_cb,
                            (abs_pos.0 + content_x, abs_pos.1 + content_y),
                        );
                    }
                }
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
                            .map(|max_base| max_base - flex_item_baseline(child, ctx))
                            .unwrap_or(0.0),
                        _ => 0.0,
                    }
                };
                child.y = content_y + line_cross_pos[li] + cross_off + child.margin.top;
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
                    if let Some(ch) = content_h_def {
                        y = content_y + ch
                            - (main_pos + child.margin.bottom + child.height);
                    }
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
                        _ => 0.0,
                    }
                };
                child.x = content_x + line_cross_pos[li] + cross_off + child.margin.left;
                main_pos += child.height + child.margin.vertical() + main_gap + extra_gap;
                if auto_end {
                    main_pos += auto_share;
                }
            }
        }
    }

    if row {
        total_cross.max(container_cross.unwrap_or(0.0).min(total_cross))
    } else if let Some(ch) = content_h_def {
        ch
    } else {
        line_main_used.iter().copied().fold(0.0, f32::max)
    }
    // Note: when wrapping against max-height with auto height,
    // the used height is the tallest column, capped later by
    // clamp_height.
}

fn main_margins(child: &LayoutBox, row: bool, ctx: &Ctx) -> f32 {
    if row {
        margin_estimate(child, ctx)
    } else {
        margin_estimate_v(child, ctx)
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

fn flex_basis_size(
    child: &LayoutBox,
    container: &LayoutBox,
    row: bool,
    container_main: f32,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    // flex-basis: <length-percentage> | content | max/min/fit-content.
    if let Some(raw) = &child.styles.flex_basis {
        let low = raw.trim().to_ascii_lowercase();
        if low == "content" {
            return if row {
                natural_width_hb_raw(child, content_h_def, None, ctx)
            } else {
                natural_height(child, content_w, ctx)
            };
        }
        if let Some(kw) = sizing_keyword(raw) {
            return match (row, kw) {
                (true, SizingKw::MinContent) => {
                    min_content_width_hb(child, content_h_def, None, ctx)
                }
                (true, _) => natural_width_hb_raw(child, content_h_def, None, ctx),
                (false, SizingKw::MinContent) => {
                    natural_height(child, min_content_width(child, ctx), ctx)
                }
                (false, _) => natural_height(child, content_w, ctx),
            };
        }
        if low != "auto" {
            // Percentage basis resolves against the container main
            // size; indefinite main size makes it behave as content.
            if raw.contains('%') && !container_main.is_finite() {
                return if row {
                    natural_width_hb_raw(child, content_h_def, None, ctx)
                } else {
                    natural_height(child, content_w, ctx)
                };
            }
            {
                let basis = if container_main.is_finite() { container_main } else { content_w };
                if let Some(v) = eval(raw, basis, child.styles.font_size, ctx) {
                    let pad = if row {
                        extras_estimate_w(child, ctx)
                    } else {
                        extras_estimate_h(child, ctx)
                    };
                    return if child.styles.box_sizing_border { v } else { v + pad };
                }
            }
        }
    }
    if row {
        if let Some(w) = definite_width_value(child, Some(content_w), ctx) {
            return w;
        }
        if let Some(raw) = &child.styles.width {
            if let Some(kw) = sizing_keyword(raw) {
                return match kw {
                    SizingKw::MinContent => {
                        min_content_width_hb(child, content_h_def, None, ctx)
                    }
                    _ => natural_width_hb(child, content_h_def, None, ctx),
                };
            }
        }
        // Max-content contribution, with stretch height feeding
        // aspect-ratio transfer. Not capped at the container:
        // hypothetical size may overflow; flexible-length
        // resolution (with the automatic minimum) shrinks it.
        flex_item_width_contribution(child, container, content_h_def, false, ctx)
    } else {
        if let Some(h) = definite_height_value(child, content_h_def, ctx) {
            return h;
        }
        if let Some(raw) = &child.styles.height {
            if let Some(kw) = sizing_keyword(raw) {
                return match kw {
                    SizingKw::MinContent => {
                        natural_height(child, min_content_width(child, ctx), ctx)
                    }
                    _ => natural_height(child, content_w, ctx),
                };
            }
        }
        flex_item_height_contribution(child, container, Some(content_w), false, ctx)
    }
}

/// Explicit min main size (length/percentage/keyword), border-box.
fn flex_main_min_explicit(
    child: &LayoutBox,
    row: bool,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> Option<f32> {
    let raw = if row { &child.styles.min_width } else { &child.styles.min_height };
    let raw = raw.as_ref()?;
    if let Some(kw) = sizing_keyword(raw) {
        return Some(match (row, kw) {
            (true, SizingKw::MinContent) => min_content_width_raw(child, content_h_def, None, ctx),
            (true, _) => natural_width_hb(child, content_h_def, None, ctx),
            (false, SizingKw::MinContent) => {
                natural_height(child, min_content_width(child, ctx), ctx)
            }
            (false, _) => natural_height(child, content_w, ctx),
        });
    }
    let basis = if row {
        Some(content_w)
    } else {
        content_h_def
    };
    if raw.contains('%') && basis.is_none() {
        return Some(0.0);
    }
    let v = eval(raw, basis.unwrap_or(0.0), child.styles.font_size, ctx)?;
    Some(if child.styles.box_sizing_border {
        v
    } else if row {
        v + extras_estimate_w(child, ctx)
    } else {
        v + extras_estimate_h(child, ctx)
    })
}

fn flex_main_max_explicit(
    child: &LayoutBox,
    row: bool,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> Option<f32> {
    let raw = if row { &child.styles.max_width } else { &child.styles.max_height };
    let raw = raw.as_ref()?;
    if let Some(kw) = sizing_keyword(raw) {
        return Some(match (row, kw) {
            (true, SizingKw::MinContent) => min_content_width_raw(child, content_h_def, None, ctx),
            (true, _) => natural_width_hb(child, content_h_def, None, ctx),
            (false, SizingKw::MinContent) => {
                natural_height(child, min_content_width(child, ctx), ctx)
            }
            (false, _) => natural_height(child, content_w, ctx),
        });
    }
    let basis = if row { Some(content_w) } else { content_h_def };
    if raw.contains('%') && basis.is_none() {
        return None;
    }
    let v = eval(raw, basis.unwrap_or(0.0), child.styles.font_size, ctx)?;
    Some(if child.styles.box_sizing_border {
        v
    } else if row {
        v + extras_estimate_w(child, ctx)
    } else {
        v + extras_estimate_h(child, ctx)
    })
}

/// Automatic minimum size of a flex item (min-width/height: auto):
/// the content-based minimum, capped by the specified size
/// suggestion and any definite max size. Zero when the item's
/// overflow in the main axis is not visible.
fn flex_automatic_min(
    child: &LayoutBox,
    container: &LayoutBox,
    row: bool,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    let overflow = if row { child.styles.overflow_x } else { child.styles.overflow_y };
    if overflow != Overflow::Visible {
        return 0.0;
    }
    // Specified size suggestion: definite width/height, or a
    // definite flex-basis.
    let mut suggestion: Option<f32> = None;
    if let Some(raw) = &child.styles.flex_basis {
        let low = raw.trim().to_ascii_lowercase();
        if low != "auto" && low != "content" && sizing_keyword(raw).is_none() {
            let basis = if row { Some(content_w) } else { content_h_def };
            if !(raw.contains('%') && basis.is_none()) {
                if let Some(v) = eval(raw, basis.unwrap_or(0.0), child.styles.font_size, ctx) {
                    suggestion = Some(if child.styles.box_sizing_border {
                        v
                    } else if row {
                        v + extras_estimate_w(child, ctx)
                    } else {
                        v + extras_estimate_h(child, ctx)
                    });
                }
            }
        }
    }
    if suggestion.is_none() {
        suggestion = if row {
            definite_width_value(child, Some(content_w), ctx)
        } else {
            definite_height_value(child, content_h_def, ctx)
        };
    }
    let content_min = if row {
        // Transferred size through an aspect ratio from a
        // definite cross size is part of the content minimum.
        let transferred = definite_height_value(child, content_h_def, ctx)
            .and_then(|h| width_from_height(child, h, ctx));
        let align = resolve_align(child, child.styles.align_self.unwrap_or(container.styles.align_items), true);
        let forced_h = if align == Align::Stretch && child.styles.height.is_none() {
            content_h_def.map(|h| {
                (h - margin_estimate_v(child, ctx)).max(0.0)
            })
        } else {
            None
        };
        let raw = min_content_width_raw(child, content_h_def, forced_h, ctx);
        match transferred {
            Some(w) => w.max(raw),
            None => raw,
        }
    } else {
        let cross_w = definite_width_value(child, Some(content_w), ctx)
            .unwrap_or(content_w);
        let transferred = height_from_width(child, cross_w, ctx)
            .filter(|_| intrinsic_ratio(child, ctx).is_some() && child.children.is_empty());
        match transferred {
            Some(h) => h,
            None => natural_height_raw(child, cross_w, ctx),
        }
    };
    let mut floor = content_min;
    if let Some(s) = suggestion {
        floor = floor.min(s);
    }
    if let Some(m) = flex_main_max_explicit(child, row, content_w, content_h_def, ctx) {
        floor = floor.min(m);
    }
    floor.max(0.0)
}

/// Floor for a flex item's main size: explicit min, else the
/// automatic minimum.
fn flex_main_floor(
    child: &LayoutBox,
    container: &LayoutBox,
    row: bool,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    match flex_main_min_explicit(child, row, content_w, content_h_def, ctx) {
        Some(v) => v.max(0.0),
        None => flex_automatic_min(child, container, row, content_w, content_h_def, ctx),
    }
}

fn edge_estimate_v(raw: &[String; 4], b: &LayoutBox, ctx: &Ctx) -> f32 {
    let t = eval(&raw[0], 0.0, b.styles.font_size, ctx).unwrap_or(0.0);
    let bot = eval(&raw[2], 0.0, b.styles.font_size, ctx).unwrap_or(0.0);
    (t + bot).max(0.0)
}

fn clamp_main(
    child: &LayoutBox,
    size: f32,
    row: bool,
    content_w: f32,
    content_h_def: Option<f32>,
    ctx: &Ctx,
) -> f32 {
    if row {
        let mut probe = LayoutBox::new(&child.tag, child.box_type, child.styles.clone(), "");
        probe.padding = Edge {
            top: 0.0,
            right: eval(&child.styles.padding[1], content_w, child.styles.font_size, ctx).unwrap_or(0.0),
            bottom: 0.0,
            left: eval(&child.styles.padding[3], content_w, child.styles.font_size, ctx).unwrap_or(0.0),
        };
        probe.border = Edge {
            top: 0.0,
            right: eval(&child.styles.border_width[1], content_w, child.styles.font_size, ctx).unwrap_or(0.0),
            bottom: 0.0,
            left: eval(&child.styles.border_width[3], content_w, child.styles.font_size, ctx).unwrap_or(0.0),
        };
        clamp_width(&probe, size, content_w, ctx)
    } else {
        let dims = Dimensions::child(content_w, content_h_def);
        let mut probe = LayoutBox::new(&child.tag, child.box_type, child.styles.clone(), "");
        probe.padding = Edge {
            top: eval(&child.styles.padding[0], content_w, child.styles.font_size, ctx).unwrap_or(0.0),
            right: 0.0,
            bottom: eval(&child.styles.padding[2], content_w, child.styles.font_size, ctx).unwrap_or(0.0),
            left: 0.0,
        };
        probe.border = Edge {
            top: eval(&child.styles.border_width[0], content_w, child.styles.font_size, ctx).unwrap_or(0.0),
            right: 0.0,
            bottom: eval(&child.styles.border_width[2], content_w, child.styles.font_size, ctx).unwrap_or(0.0),
            left: 0.0,
        };
        clamp_height(&probe, size, &dims, ctx)
    }
}

/// (start offset, extra gap between items) for justify/align-content.
fn distribute(kind: Justify, free: f32, count: usize) -> (f32, f32) {
    if count == 0 {
        return (0.0, 0.0);
    }
    if free <= 0.0 {
        // Overflow: end/center alignment overflows past the
        // start side; space distribution falls back to start.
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
                if last.text.is_some() && last.tag == "#text-item" {
                    let t = child.text.clone().unwrap();
                    let cur = last.text.clone().unwrap();
                    last.text = Some(if t == " " || cur.ends_with(' ') {
                        alloc::format!("{}{}", cur, t)
                    } else {
                        alloc::format!("{} {}", cur, t)
                    });
                    continue;
                }
            }
            let mut item_styles = child.styles.clone();
            sanitize_text_styles(&mut item_styles);
            item_styles.display = BoxType::Block;
            let mut item = LayoutBox::new("#text-item", BoxType::Block, item_styles, "");
            item.dom_path = child.dom_path.clone();
            item.is_link = child.is_link;
            item.text = child.text.clone();
            out.push(item);
        } else {
            out.push(child);
        }
    }
    // Trim anonymous items that are pure whitespace.
    out.retain(|c| !(c.tag == "#text-item" && c.text.as_deref().map(|t| t.trim().is_empty()).unwrap_or(false)));
    b.children = out;
}

/// Natural height estimate (for column-flex hypothetical sizes and
/// table row measurement): lays out a clone? No — estimates from
/// content: text lines at the given width, block children stacked,
/// flex row = tallest item, etc.
fn natural_height(b: &LayoutBox, avail_width: f32, ctx: &Ctx) -> f32 {
    natural_height_inner(b, avail_width, false, ctx)
}

/// Content height ignoring the box's own height property
/// (automatic minimum size in column flex).
fn natural_height_raw(b: &LayoutBox, avail_width: f32, ctx: &Ctx) -> f32 {
    natural_height_inner(b, avail_width, true, ctx)
}

fn natural_height_inner(
    b: &LayoutBox,
    avail_width: f32,
    ignore_height: bool,
    ctx: &Ctx,
) -> f32 {
    if !ignore_height {
        if let Some(h) = definite_height_value(b, None, ctx) {
            return h;
        }
    }
    // Aspect transfer from a definite width (or the width this
    // box will be laid out at, for replaced/aspect boxes).
    if b.styles.height.is_none()
        || b.styles.height.as_ref().map(|h| sizing_keyword(h).is_some()).unwrap_or(false)
    {
        let width = definite_width_value(b, Some(avail_width), ctx)
            .or(if intrinsic_ratio(b, ctx).is_some() && avail_width > 0.0 {
                Some(avail_width)
            } else {
                None
            });
        if let Some(w) = width {
            if let Some(h) = height_from_width(b, w, ctx) {
                if b.children.is_empty() && b.text.is_none() {
                    return h;
                }
            }
        }
    }
    let pad = edge_estimate_v(&b.styles.padding, b, ctx)
        + edge_estimate_v(&b.styles.border_width, b, ctx);
    let content_w = (avail_width - edge_estimate(&b.styles.padding, b, ctx)).max(10.0);
    let content = if let Some(text) = &b.text {
        let lh = b.styles.line_height(ctx);
        match b.styles.white_space {
            WhiteSpace::Pre | WhiteSpace::PreWrap => {
                text.split('\n').count() as f32 * lh
            }
            WhiteSpace::Nowrap => lh,
            _ => {
                let w = text_width(b, &collapse_ws(text));
                let ratio = w / content_w;
                let lines = (ratio as i32 as f32 + if ratio > ratio as i32 as f32 { 1.0 } else { 0.0 }).max(1.0);
                lines * lh
            }
        }
    } else if b.image.is_some() {
        b.image.as_ref().map(|i| i.height as f32).unwrap_or(0.0)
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
    } else if is_math_tag(&b.tag) {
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
                if matches!(b.styles.flex_direction, FlexDirection::Row | FlexDirection::RowReverse) {
                    if b.styles.flex_wrap {
                        // Simulate lines at the available width.
                        let main_gap = gap_value(&b.styles.column_gap, b, content_w, ctx);
                        let cross_gap = gap_value(&b.styles.row_gap, b, 0.0, ctx);
                        let mut total = 0.0f32;
                        let mut line_w = 0.0f32;
                        let mut line_h = 0.0f32;
                        let mut line_items = 0usize;
                        for item in &items {
                            let iw = flex_item_width_contribution(item, b, None, false, ctx)
                                + margin_estimate(item, ctx);
                            let ih = flex_item_height_contribution(item, b, Some(iw), false, ctx)
                                + margin_estimate_v(item, ctx);
                            let added = if line_items == 0 { iw } else { iw + main_gap };
                            if line_items > 0 && line_w + added > content_w + 0.5 {
                                total += line_h + cross_gap;
                                line_w = iw;
                                line_h = ih;
                                line_items = 1;
                            } else {
                                line_w += added;
                                line_h = line_h.max(ih);
                                line_items += 1;
                            }
                        }
                        total + line_h
                    } else {
                        items
                            .iter()
                            .map(|c| {
                                flex_item_height_contribution(c, b, Some(content_w), false, ctx)
                                    + margin_estimate_v(c, ctx)
                            })
                            .fold(0.0, f32::max)
                    }
                } else {
                    let gap = gap_value(&b.styles.row_gap, b, 0.0, ctx);
                    let mut total = gap * (items.len().saturating_sub(1)) as f32;
                    for item in &items {
                        total += flex_item_height_contribution(item, b, Some(content_w), false, ctx)
                            + margin_estimate_v(item, ctx);
                    }
                    total
                }
            }
            BoxType::Table => {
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
                for child in &b.children {
                    if child.is_out_of_flow() || child.box_type == BoxType::None {
                        continue;
                    }
                    if is_whitespace_text(child) {
                        continue;
                    }
                    if child.is_inline_level() {
                        run_w += natural_width(child, ctx);
                        run_h = run_h.max(natural_height(child, content_w, ctx));
                        if run_w > content_w && run_h > 0.0 {
                            total += run_h;
                            run_w = natural_width(child, ctx);
                            run_h = natural_height(child, content_w, ctx);
                        }
                    } else {
                        total += run_h;
                        run_h = 0.0;
                        run_w = 0.0;
                        total += natural_height(child, content_w, ctx)
                            + margin_estimate_v(child, ctx);
                    }
                }
                total + run_h
            }
        }
    };
    content + pad
}

// ---------------------------------------------------------------------
// Grid layout (basic tracks)
// ---------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Track {
    Fixed(f32),
    Fr(f32),
    Auto,
}

fn grid_tracks(raw: Option<&str>, b: &LayoutBox, ctx: &Ctx) -> Vec<Track> {
    let Some(raw) = raw else { return Vec::new() };
    let mut out = Vec::new();
    for tok in css::split_value_tokens(raw) {
        let low = tok.to_ascii_lowercase();
        if let Some(inner) = low.strip_prefix("repeat(").and_then(|s| s.strip_suffix(')')) {
            let parts = css::split_top_level(inner, ',');
            if parts.len() >= 2 {
                if let Ok(n) = parts[0].trim().parse::<usize>() {
                    let sub = grid_tracks(Some(&parts[1..].join(",")), b, ctx);
                    for _ in 0..n.min(64) {
                        out.extend(sub.iter().copied());
                    }
                    continue;
                }
            }
        }
        if low.starts_with("minmax(") {
            // minmax(min, max): prefer max if fixed/fr, else min.
            let inner = &tok[7..tok.len().saturating_sub(1)];
            let parts = css::split_top_level(inner, ',');
            let pick = if parts.len() >= 2 { parts[1].trim() } else { parts[0].trim() };
            out.extend(grid_tracks(Some(pick), b, ctx));
            continue;
        }
        if let Some(fr) = low.strip_suffix("fr") {
            out.push(Track::Fr(fr.parse().unwrap_or(1.0)));
        } else if low == "auto" || low.contains("content") {
            out.push(Track::Auto);
        } else if let Some(v) = eval(&tok, b.content_width.max(ctx.vw), b.styles.font_size, ctx) {
            out.push(Track::Fixed(v));
        } else {
            out.push(Track::Auto);
        }
    }
    out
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
    split_text_children(b);
    merge_text_items(b);
    let content_x = b.border.left + b.padding.left;
    let content_y = b.border.top + b.padding.top;
    let content_w = b.content_width;
    let content_h_def = definite_height.map(|h| (h - extras_h(b)).max(0.0));
    let col_gap = gap_value(&b.styles.column_gap, b, content_w, ctx);
    let row_gap = gap_value(&b.styles.row_gap, b, content_h_def.unwrap_or(0.0), ctx);
    let mut items: Vec<usize> = (0..b.children.len())
        .filter(|&i| b.children[i].box_type != BoxType::None && !b.children[i].is_out_of_flow())
        .collect();
    items.sort_by_key(|&i| b.children[i].styles.order);
    if items.is_empty() {
        return 0.0;
    }
    let mut tracks = grid_tracks(b.styles.grid_template_columns.as_deref(), b, ctx);
    if tracks.is_empty() {
        tracks.push(Track::Fr(1.0));
    }
    let ncols = tracks.len();
    // Placement: row-major with column spans.
    let mut placement: Vec<(usize, usize, usize)> = Vec::new(); // (item pos, row, col)
    let mut row = 0usize;
    let mut col = 0usize;
    for (pos, &i) in items.iter().enumerate() {
        let span = grid_span(&b.children[i].styles.grid_column).min(ncols);
        if col + span > ncols {
            row += 1;
            col = 0;
        }
        placement.push((pos, row, col));
        col += span;
        if col >= ncols {
            col = 0;
            row += 1;
        }
    }
    let nrows = placement.iter().map(|p| p.1).max().unwrap_or(0) + 1;
    // Column widths.
    let mut col_w: Vec<f32> = vec![0.0; ncols];
    let mut fr_total = 0.0f32;
    let mut fixed_total = col_gap * (ncols.saturating_sub(1)) as f32;
    for (ci, track) in tracks.iter().enumerate() {
        match track {
            Track::Fixed(v) => {
                col_w[ci] = *v;
                fixed_total += *v;
            }
            Track::Fr(f) => fr_total += *f,
            Track::Auto => {
                let mut w = 0.0f32;
                for &(pos, _, c) in &placement {
                    if c == ci {
                        w = w.max(natural_width(&b.children[items[pos]], ctx));
                    }
                }
                col_w[ci] = w;
                fixed_total += w;
            }
        }
    }
    if fr_total > 0.0 {
        let remaining = (content_w - fixed_total).max(0.0);
        for (ci, track) in tracks.iter().enumerate() {
            if let Track::Fr(f) = track {
                col_w[ci] = remaining * f / fr_total;
            }
        }
    }
    let row_tracks = grid_tracks(b.styles.grid_template_rows.as_deref(), b, ctx);
    // Lay out items at cell width; row heights from tallest.
    let mut row_h: Vec<f32> = vec![0.0; nrows];
    for &(pos, r, c) in &placement {
        let i = items[pos];
        let span = grid_span(&b.children[i].styles.grid_column).min(ncols - c);
        let cell_w: f32 = col_w[c..c + span].iter().sum::<f32>()
            + col_gap * (span.saturating_sub(1)) as f32;
        let align = resolve_align(&b.children[i], b.children[i].styles.align_self.unwrap_or(b.styles.align_items), true);
        let forced_w = if b.children[i].styles.width.is_none() {
            Some((cell_w - margin_estimate(&b.children[i], ctx)).max(0.0))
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
        };
        let child = &mut b.children[i];
        child.x = content_x;
        child.y = content_y;
        calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + content_y));
        row_h[r] = row_h[r].max(child.height + child.margin.vertical());
    }
    for (ri, track) in row_tracks.iter().enumerate() {
        if ri >= nrows {
            break;
        }
        if let Track::Fixed(v) = track {
            row_h[ri] = row_h[ri].max(*v);
        }
    }
    if let Some(ch) = content_h_def {
        // Implicit rows in a definite-height grid stretch to fill
        // it (align-content: normal/stretch). Without this a
        // chess/sudoku board (columns templated, rows implicit,
        // fixed square height) collapsed to content-height rows
        // at the top with blank space below.
        if row_tracks.is_empty() && nrows > 0 {
            let used: f32 = row_h.iter().sum::<f32>()
                + row_gap * (nrows.saturating_sub(1)) as f32;
            if ch > used {
                let extra = (ch - used) / nrows as f32;
                for h in row_h.iter_mut() { *h += extra; }
            }
        }
        let fr_rows: Vec<usize> = row_tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| matches!(t, Track::Fr(_)))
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
                    .map(|&i| match row_tracks[i] {
                        Track::Fr(f) => f,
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
                    if let Track::Fr(f) = row_tracks[i] {
                        if row_h[i] > unit * f {
                            frozen[i] = true;
                            froze_any = true;
                        }
                    }
                }
                if !froze_any {
                    for &i in &fr_rows {
                        if !frozen[i] {
                            if let Track::Fr(f) = row_tracks[i] {
                                row_h[i] = unit * f;
                            }
                        }
                    }
                    break;
                }
            }
        }
    }
    // Place.
    let mut col_x: Vec<f32> = Vec::new();
    let mut acc = content_x;
    for w in &col_w {
        col_x.push(acc);
        acc += w + col_gap;
    }
    let mut row_y: Vec<f32> = Vec::new();
    let mut acc = content_y;
    for h in &row_h {
        row_y.push(acc);
        acc += h + row_gap;
    }
    for &(pos, r, c) in &placement {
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
                forced_height: Some((row_h[r] - b.children[i].margin.vertical()).max(0.0)),
                shrink: true,
            };
            let child = &mut b.children[i];
            calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + content_y));
        }
        let child = &mut b.children[i];
        child.x = col_x[c] + child.margin.left;
        child.y = row_y[r] + child.margin.top;
    }
    row_h.iter().sum::<f32>() + row_gap * (nrows.saturating_sub(1)) as f32
}

// ---------------------------------------------------------------------
// Table layout (colspan/rowspan, CSS column widths)
// ---------------------------------------------------------------------

fn table_rows(b: &LayoutBox) -> Vec<(Option<usize>, usize)> {
    let mut rows = Vec::new();
    for (i, child) in b.children.iter().enumerate() {
        if child.tag == "tr" {
            rows.push((None, i));
        } else if matches!(child.tag.as_str(), "thead" | "tbody" | "tfoot") {
            for (j, grand) in child.children.iter().enumerate() {
                if grand.tag == "tr" {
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
    for (section, tr_idx) in &rows {
        let tr = match section {
            None => &b.children[*tr_idx],
            Some(s) => &b.children[*s].children[*tr_idx],
        };
        let mut col = 0usize;
        for cell in tr.children.iter().filter(|c| c.tag == "td" || c.tag == "th") {
            let span = span_attr(cell, "colspan");
            let w = natural_width(cell, ctx) / span as f32;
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
    let grid = col_w.iter().sum::<f32>() + spacing * (col_w.len() + 1) as f32;
    // A caption wider than the grid widens the table.
    let caption = b.children.iter()
        .filter(|c| c.tag == "caption")
        .map(|c| natural_width(c, ctx))
        .fold(0.0f32, f32::max);
    grid.max(caption)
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
    // Caption above the grid.
    for i in 0..b.children.len() {
        if b.children[i].tag == "caption" {
            let dims = Dimensions::child(content_w, None);
            let child = &mut b.children[i];
            child.x = content_x;
            child.y = content_y;
            calculate_layout(child, &dims, ctx, abs_cb, (abs_pos.0 + content_x, abs_pos.1 + content_y));
            content_y += child.height;
        }
    }
    let rows = table_rows(b);
    if rows.is_empty() {
        return content_y - (b.border.top + b.padding.top);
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
    // Placement with rowspan occupancy.
    // placed[row] = Vec of (section, tr_idx, cell_idx, col, colspan, rowspan)
    #[derive(Clone, Copy)]
    struct Placed {
        section: Option<usize>,
        tr_idx: usize,
        cell_idx: usize,
        col: usize,
        colspan: usize,
        rowspan: usize,
    }
    let mut placed: Vec<Vec<Placed>> = Vec::new();
    let mut occupied: Vec<Vec<bool>> = Vec::new();
    let mut ncols = col_hints.len();
    for (ri, (section, tr_idx)) in rows.iter().enumerate() {
        while occupied.len() <= ri {
            occupied.push(Vec::new());
        }
        let tr = match section {
            None => &b.children[*tr_idx],
            Some(s) => &b.children[*s].children[*tr_idx],
        };
        let mut row_placed: Vec<Placed> = Vec::new();
        let mut col = 0usize;
        for (ci, cell) in tr.children.iter().enumerate() {
            if cell.tag != "td" && cell.tag != "th" {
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
            row_placed.push(Placed {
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
    if ncols == 0 {
        return 0.0;
    }
    // Column widths: specified (cell/col) > natural; then fit to
    // the table content width by distributing/shrinking.
    let mut col_w: Vec<f32> = vec![0.0; ncols];
    let mut col_fixed: Vec<bool> = vec![false; ncols];
    for ci in 0..ncols {
        if let Some(Some(w)) = col_hints.get(ci) {
            col_w[ci] = *w;
            col_fixed[ci] = true;
        }
    }
    for row_placed in &placed {
        for p in row_placed {
            let cell = get_cell(b, p.section, p.tr_idx, p.cell_idx);
            if let Some(raw) = &cell.styles.width {
                if let Some(v) = eval(raw, content_w, cell.styles.font_size, ctx) {
                    let w = if cell.styles.box_sizing_border {
                        v
                    } else {
                        v + edge_estimate(&cell.styles.padding, cell, ctx)
                    };
                    let share = w / p.colspan as f32;
                    for k in 0..p.colspan {
                        col_w[p.col + k] = col_w[p.col + k].max(share);
                        col_fixed[p.col + k] = true;
                    }
                    continue;
                }
            }
            let natural = natural_width(cell, ctx) / p.colspan as f32;
            for k in 0..p.colspan {
                if !col_fixed[p.col + k] {
                    col_w[p.col + k] = col_w[p.col + k].max(natural);
                }
            }
        }
    }
    let spacing_total = spacing * (ncols + 1) as f32;
    let total: f32 = col_w.iter().sum();
    let avail = (content_w - spacing_total).max(0.0);
    if total > 0.0 && (total - avail).abs() > 0.5 {
        if total < avail {
            // Distribute extra to non-fixed columns (or all).
            let flexible: Vec<usize> = (0..ncols).filter(|&i| !col_fixed[i]).collect();
            let targets = if flexible.is_empty() { (0..ncols).collect::<Vec<_>>() } else { flexible };
            let extra = (avail - total) / targets.len() as f32;
            for i in targets {
                col_w[i] += extra;
            }
        } else if !b.styles.table_layout_fixed {
            let scale = avail / total;
            for w in col_w.iter_mut() {
                *w = (*w * scale).max(8.0);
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
            };
            let cell = get_cell_mut(b, p.section, p.tr_idx, p.cell_idx);
            cell.x = 0.0;
            cell.y = 0.0;
            calculate_layout(cell, &dims, ctx, abs_cb, abs_pos);
            if p.rowspan == 1 {
                row_h[ri] = row_h[ri].max(cell.height);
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
        if row_h[ri] == 0.0 {
            row_h[ri] = b.styles.line_height(ctx);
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
    // Positions.
    let mut col_x: Vec<f32> = Vec::new();
    let mut acc = content_x + spacing;
    for w in &col_w {
        col_x.push(acc);
        acc += w + spacing;
    }
    let mut row_y: Vec<f32> = Vec::new();
    let mut acc = content_y + spacing;
    for h in &row_h {
        row_y.push(acc);
        acc += h + spacing;
    }
    // Section/tr boxes. A section spans the full extent of its
    // rows; each tr is offset within its section.
    let table_w = col_x.last().copied().unwrap_or(content_x)
        + col_w.last().copied().unwrap_or(0.0)
        - content_x;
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
            let extra = (cell.content_height - content_h).max(0.0);
            let dy = match (valign.as_str(), cell.styles.vertical_align) {
                ("top", _) | (_, VerticalAlign::Top) => 0.0,
                ("bottom", _) | (_, VerticalAlign::Bottom) => extra,
                _ => extra / 2.0, // middle default for cells
            };
            if dy > 0.5 {
                for child in cell.children.iter_mut() {
                    child.y += dy;
                }
            }
        }
    }
    let total_h = row_h.iter().sum::<f32>() + spacing * (nrows + 1) as f32;
    (content_y - (b.border.top + b.padding.top)) + total_h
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
                calculate_layout(child, &dims, ctx, abs_cb, abs_pos);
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
                calculate_layout(child, &dims, ctx, abs_cb, abs_pos);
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
                calculate_layout(child, &dims, ctx, abs_cb, abs_pos);
                x += child.width;
                h = h.max(child.height);
            }
            if b.tag == "mroot" && b.children.len() > 1 {
                let dims = Dimensions::shrink(content_w, None);
                let index = &mut b.children[1];
                index.x = content_x;
                index.y = content_y;
                calculate_layout(index, &dims, ctx, abs_cb, abs_pos);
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
                    calculate_layout(cell, &dims, ctx, abs_cb, abs_pos);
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
                let dims = Dimensions::shrink(content_w, None);
                let child = &mut b.children[i];
                child.x = x;
                child.y = content_y;
                calculate_layout(child, &dims, ctx, abs_cb, abs_pos);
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
