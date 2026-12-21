//! Public types and readers for SolidWorks 2D drawing geometry.

pub(crate) mod appearance;
pub(crate) mod balloon;
pub(crate) mod binary_scan;
pub(crate) mod dimension;
pub(crate) mod display_list;
pub(crate) mod face_tessellation;
pub(crate) mod hidden_line;
pub(crate) mod placement;
pub(crate) mod shading;
pub(crate) mod sheet_compose;
pub(crate) mod sheet_format;
pub(crate) mod tables;
pub(crate) mod view_edges;
pub(crate) mod view_geometry;
pub(crate) mod weldment_table;

/// 2D point in sheet-space metres.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vec2 {
    /// X coordinate in metres.
    pub x: f64,
    /// Y coordinate in metres.
    pub y: f64,
}

/// 3D point or vector in model/view-space metres.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vec3 {
    /// X coordinate.
    pub x: f64,
    /// Y coordinate.
    pub y: f64,
    /// Z coordinate.
    pub z: f64,
}

/// 3D edge segment recovered from cached drawing views.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Line3D {
    /// Segment start point.
    pub start: Vec3,
    /// Segment end point.
    pub end: Vec3,
    /// Byte offset of the source record in `Contents/VBLists`.
    pub source_offset: u64,
    /// Source record type byte.
    pub source_record_type: u8,
}

/// Cached face mesh recovered from `Contents/VBLists`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FaceTessellation {
    /// Byte offset of the face record.
    pub source_offset: u64,
    /// Exact descriptor-table offset.
    pub source_table_offset: u64,
    /// Nearest preceding model-reference group offset.
    pub source_group_offset: u64,
    /// Source model stem recovered from the nearest preceding serialized path.
    pub referenced_document: String,
    /// Mesh vertices in model metres.
    pub vertices: Vec<Vec3>,
    /// Per-vertex normals.
    pub normals: Vec<Vec3>,
    /// Original triangle-strip lengths.
    pub strip_lengths: Vec<u32>,
    /// Expanded triangle index triples.
    pub triangles: Vec<[u32; 3]>,
}

/// Scope of a recovered visual-property record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DrawingAppearanceScope {
    /// Class-level visual-property definition.
    #[default]
    ClassDefinition,
    /// Inline unresolved visual-property record.
    InlineUnresolved,
}

/// Cached SolidWorks visual-property definition recovered from `Contents/VBLists`.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawingAppearance {
    /// Optional appearance name.
    pub name: String,
    /// Canonical `0xRRGGBB` base colour.
    pub rgb: u32,
    /// Opacity in `[0.0, 1.0]`.
    pub opacity: f64,
    /// Byte offset of the record.
    pub source_offset: u64,
    /// Definition scope.
    pub scope: DrawingAppearanceScope,
    /// Whether ambient/diffuse/specular material response was decoded.
    pub has_material_response: bool,
}

impl Default for DrawingAppearance {
    fn default() -> Self {
        Self {
            name: String::new(),
            rgb: 0xC0C0C0,
            opacity: 1.0,
            source_offset: 0,
            scope: DrawingAppearanceScope::ClassDefinition,
            has_material_response: false,
        }
    }
}

/// Kind of cached SolidWorks scene light.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DrawingLightKind {
    /// Ambient scene light.
    #[default]
    Ambient,
    /// Directional scene light.
    Directional,
}

/// Cached SolidWorks scene-light record.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawingSceneLight {
    /// Light kind.
    pub kind: DrawingLightKind,
    /// Light name.
    pub name: String,
    /// Ambient intensity.
    pub ambient: f64,
    /// Diffuse intensity.
    pub diffuse: f64,
    /// Specular intensity.
    pub specular: f64,
    /// Canonical `0xRRGGBB` light colour.
    pub rgb: u32,
    /// Whether the light is enabled.
    pub enabled: bool,
    /// Light direction vector (for directional lights).
    pub direction: Vec3,
    /// Byte offset of the record.
    pub source_offset: u64,
}

impl Default for DrawingSceneLight {
    fn default() -> Self {
        Self {
            kind: DrawingLightKind::Ambient,
            name: String::new(),
            ambient: 0.0,
            diffuse: 0.0,
            specular: 0.0,
            rgb: 0xFFFFFF,
            enabled: true,
            direction: Vec3::default(),
            source_offset: 0,
        }
    }
}

/// Visibility interval along a 3D line parameter `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineVisibilitySpan {
    /// Start parameter in `[0.0, 1.0]`.
    pub start_fraction: f64,
    /// End parameter in `[0.0, 1.0]`.
    pub end_fraction: f64,
    /// Whether this span is hidden behind tessellated faces.
    pub hidden: bool,
}

impl Default for LineVisibilitySpan {
    fn default() -> Self {
        Self {
            start_fraction: 0.0,
            end_fraction: 1.0,
            hidden: false,
        }
    }
}

/// Axis-aligned 2D rectangle in sheet metres.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect2 {
    /// Minimum corner `(min_x, min_y)`.
    pub min: Vec2,
    /// Maximum corner `(max_x, max_y)`.
    pub max: Vec2,
}

/// Stroke dash pattern for 2D lines and arcs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LinePattern {
    /// Continuous solid line.
    #[default]
    Solid,
    /// Hidden dashed line.
    Hidden,
    /// Centerline dash-dot pattern.
    Center,
    /// Chain line pattern.
    Chain,
    /// Thick chain line pattern.
    ChainThick,
    /// Phantom line pattern.
    Phantom,
    /// Stitch line pattern.
    Stitch,
}

/// Visual stroke style for 2D lines and arcs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LineStyle {
    /// Canonical `0xRRGGBB` stroke colour.
    pub rgb: u32,
    /// Dash pattern.
    pub pattern: LinePattern,
    /// Raw SolidWorks line-style code.
    pub source_line_style: i32,
    /// Raw SolidWorks line-weight index (`swLineWeights_e`).
    pub source_line_weight: i32,
}

/// 2D line segment in sheet-space metres.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Line2D {
    /// Start point in sheet metres.
    pub start: Vec2,
    /// End point in sheet metres.
    pub end: Vec2,
    /// Stroke style.
    pub style: LineStyle,
    /// Source table or layer identifier.
    pub source_table: String,
}

/// Circular 2D arc in sheet-space metres.
#[derive(Debug, Clone, PartialEq)]
pub struct Arc2D {
    /// Start point in sheet metres.
    pub start: Vec2,
    /// End point in sheet metres.
    pub end: Vec2,
    /// Arc centre in sheet metres.
    pub center: Vec2,
    /// Plane normal Z (`> 0` means counter-clockwise traversal).
    pub normal_z: f64,
    /// Stroke style.
    pub style: LineStyle,
    /// Source table or layer identifier.
    pub source_table: String,
}

impl Default for Arc2D {
    fn default() -> Self {
        Self {
            start: Vec2::default(),
            end: Vec2::default(),
            center: Vec2::default(),
            normal_z: 1.0,
            style: LineStyle::default(),
            source_table: String::new(),
        }
    }
}

/// Filled 2D triangle used for shaded drawing views and arrowheads.
#[derive(Debug, Clone, PartialEq)]
pub struct FilledTriangle2D {
    /// Three triangle vertices in sheet metres.
    pub points: [Vec2; 3],
    /// Canonical `0xRRGGBB` fill colour.
    pub rgb: u32,
    /// Opacity in `[0.0, 1.0]`.
    pub opacity: f64,
    /// Source table or layer identifier.
    pub source_table: String,
}

impl Default for FilledTriangle2D {
    fn default() -> Self {
        Self {
            points: [Vec2::default(); 3],
            rgb: 0xD9D9D9,
            opacity: 1.0,
            source_table: String::new(),
        }
    }
}

/// Horizontal text anchor alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextAnchor {
    /// Left / start aligned.
    #[default]
    Start,
    /// Centred.
    Middle,
    /// Right / end aligned.
    End,
}

/// Positioned text annotation in sheet-space metres.
#[derive(Debug, Clone, PartialEq)]
pub struct TextAnnotation {
    /// UTF-8 text string.
    pub text: String,
    /// Anchor origin in sheet metres.
    pub origin: Vec2,
    /// Rotation angle in radians.
    pub rotation_radians: f64,
    /// Text height in metres.
    pub height: f64,
    /// Optional containing width in metres.
    pub width: f64,
    /// Font family name.
    pub font_family: String,
    /// Source table or layer identifier.
    pub source_table: String,
    /// Horizontal anchor alignment.
    pub anchor: TextAnchor,
    /// Cached advance width of the complete text run in metres.
    pub rendered_width: f64,
    /// Whether `height` is cap height (`true`) or em size (`false`).
    pub height_is_cap_height: bool,
    /// Whether the font weight is bold.
    pub bold: bool,
}

impl Default for TextAnnotation {
    fn default() -> Self {
        Self {
            text: String::new(),
            origin: Vec2::default(),
            rotation_radians: 0.0,
            height: 0.0,
            width: 0.0,
            font_family: String::new(),
            source_table: String::new(),
            anchor: TextAnchor::Start,
            rendered_width: 0.0,
            height_is_cap_height: true,
            bold: false,
        }
    }
}

/// RGBA sketch bitmap placed in sheet-space metres.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RasterImage2D {
    /// Lower-left corner in sheet metres.
    pub bottom_left: Vec2,
    /// Displayed width in metres.
    pub width: f64,
    /// Displayed height in metres.
    pub height: f64,
    /// Image width in pixels.
    pub pixel_width: u32,
    /// Image height in pixels.
    pub pixel_height: u32,
    /// Raw RGBA8 pixel data (row-major, top-to-bottom).
    pub rgba: Vec<u8>,
    /// Source identifier.
    pub source_table: String,
}

/// Orientation of a recovered linear drawing dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DimensionOrientation {
    /// Horizontal dimension.
    #[default]
    Horizontal,
    /// Vertical dimension.
    Vertical,
}

/// Displayed linear drawing dimension recovered from `Contents/Definition`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Dimension {
    /// Formatted dimension text.
    pub text: String,
    /// Sheet-space text centre in metres.
    pub text_origin: Vec2,
    /// Model-space measured value in metres.
    pub measured_value_m: f64,
    /// Paper-space length in metres once view scale is applied.
    pub paper_length_m: f64,
    /// Dimension orientation.
    pub orientation: DimensionOrientation,
    /// Source byte offset in `Contents/Definition`.
    pub source_offset: u64,
    /// Source identifier.
    pub source_table: String,
}

/// BOM item balloon recovered from the drawing annotation cache.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BomBalloon {
    /// Displayed item number text.
    pub text: String,
    /// Sheet-space item-number centre in metres.
    pub text_origin: Vec2,
    /// Sheet-space leader anchor in metres.
    pub leader_anchor: Vec2,
    /// Source byte offset in `Contents/Definition`.
    pub source_offset: u64,
    /// Source identifier.
    pub source_table: String,
    /// Whether `DisplayLists` already contains the native leader polyline.
    pub has_cached_leader: bool,
    /// Endpoint of the cached leader polyline, when present.
    pub cached_leader_point: Vec2,
    /// Native displayed text height in metres (`0.0` if unavailable).
    pub text_height_m: f64,
}

/// One 2D entity on a drawing sheet.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawingEntity {
    /// 2D line segment.
    Line(Line2D),
    /// 2D circular arc.
    Arc(Arc2D),
    /// 2D filled triangle.
    FilledTriangle(FilledTriangle2D),
    /// Placed RGBA raster image.
    RasterImage(RasterImage2D),
    /// Text annotation.
    Text(TextAnnotation),
    /// Linear dimension.
    Dimension(Dimension),
    /// BOM item balloon.
    BomBalloon(BomBalloon),
}

/// All 2D entities and sheet dimensions for one drawing sheet.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DrawingSheetGeometry {
    /// Sheet name.
    pub name: String,
    /// Ordered drawing entities on this sheet.
    pub entities: Vec<DrawingEntity>,
    /// Sheet width in metres.
    pub width_m: f64,
    /// Sheet height in metres.
    pub height_m: f64,
    /// Document print widths indexed by `swLineWeights_e` values `0..8`.
    pub line_weights_m: [f64; 8],
}

/// Collection of drawing sheets parsed from `swXmlContents/Tables`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DrawingGeometry {
    /// Parsed sheets.
    pub sheets: Vec<DrawingSheetGeometry>,
}

/// One cached SolidWorks drawing view recovered from `Contents/VBLists`.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedDrawingView {
    /// Source byte offset in `Contents/VBLists`.
    pub source_offset: u64,
    /// View name.
    pub name: String,
    /// Referenced model document stem.
    pub referenced_document: String,
    /// View direction vector.
    pub direction: Vec3,
    /// View scale denominator (`1.0 / scale`).
    pub scale_denominator: f64,
    /// Whether compact `0x01`/`0x03` suppressed hidden-edge records were present.
    pub has_suppressed_edge_cache: bool,
    /// Unprojected 3D source edge segments.
    pub source_lines: Vec<Line3D>,
    /// Projected 2D view geometry.
    pub geometry: DrawingSheetGeometry,
}

impl Default for CachedDrawingView {
    fn default() -> Self {
        Self {
            source_offset: 0,
            name: String::new(),
            referenced_document: String::new(),
            direction: Vec3::default(),
            scale_denominator: 1.0,
            has_suppressed_edge_cache: false,
            source_lines: Vec::new(),
            geometry: DrawingSheetGeometry::default(),
        }
    }
}

/// Serialized view placement recovered from `Contents/Definition`.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawingViewPlacement {
    /// Source byte offset in `Contents/Definition`.
    pub source_offset: u64,
    /// View name.
    pub name: String,
    /// Row-major 3x3 model-to-view rotation matrix.
    pub model_to_view: [f64; 9],
    /// View translation in sheet metres.
    pub translation: Vec3,
    /// View scale factor.
    pub scale: f64,
    /// Outer view bounds in sheet metres.
    pub outer_bounds: Rect2,
    /// Clipping rectangle in sheet metres.
    pub clip_bounds: Rect2,
    /// Serialized sheet-space view reference point.
    pub center: Vec2,
}

impl Default for DrawingViewPlacement {
    fn default() -> Self {
        Self {
            source_offset: 0,
            name: String::new(),
            model_to_view: [0.0; 9],
            translation: Vec3::default(),
            scale: 1.0,
            outer_bounds: Rect2::default(),
            clip_bounds: Rect2::default(),
            center: Vec2::default(),
        }
    }
}

pub use appearance::{read_appearances, read_scene_lights};
pub use balloon::read_legacy_bom_balloons;
pub use dimension::read_legacy_dimensions;
pub use display_list::{
    DisplayListQuery, read_display_list_arcs, read_display_list_lines, read_display_list_text,
    read_display_object_ids,
};
pub use face_tessellation::read_face_tessellations;
pub use hidden_line::{is_line_hidden_by_tessellation, split_line_by_tessellation};
pub use placement::{clip_triangle_to_rect, read_print_line_weights, read_view_placements};
pub use sheet_compose::{CachedSheetStreams, read_cached_sheet};
pub use sheet_format::{read_sheet_format_lines, read_sheet_format_text, read_sketch_bitmap};
pub use tables::read_tables_xml;
pub use view_geometry::read_view_buckets;
pub use weldment_table::{read_legacy_weldment_table_lines, read_legacy_weldment_table_text};
