//! Pure-Rust reader and editor for SolidWorks document metadata, container streams,
//! Parasolid stream extraction, and 2D drawing geometry.

#![forbid(unsafe_code)]

pub mod container;
pub mod document;
pub mod drawing;
pub mod drawing_probe;
pub mod editor;
pub mod error;
pub(crate) mod internal;
pub mod svg_writer;
pub mod types;

pub use container::{
    CacheCellInfo, ContainerInspection, ContainerKind, DirectoryEntryInfo, EmbeddedParasolidStream,
    ParasolidExtraction, ParasolidExtractionIssue, ParasolidFrame, ParasolidPayload,
    StreamDecodeStatus, StreamInfo, UnknownMarkerInfo, UnknownRegion,
    extract_embedded_parasolid_streams, extract_parasolid_streams, inspect_container,
    inspect_container_bytes,
};
pub use document::SwxDocument;
pub use drawing::{
    Arc2D, BomBalloon, CachedDrawingView, CachedSheetStreams, Dimension, DimensionOrientation,
    DisplayListQuery, DrawingAppearance, DrawingAppearanceScope, DrawingEntity, DrawingGeometry,
    DrawingLightKind, DrawingSceneLight, DrawingSheetGeometry, DrawingViewPlacement,
    FaceTessellation, FilledTriangle2D, Line2D, Line3D, LinePattern, LineStyle, LineVisibilitySpan,
    RasterImage2D, Rect2, TextAnchor, TextAnnotation, Vec2, Vec3, clip_triangle_to_rect,
    is_line_hidden_by_tessellation, read_appearances, read_cached_sheet, read_display_list_arcs,
    read_display_list_lines, read_display_list_text, read_display_object_ids,
    read_face_tessellations, read_legacy_bom_balloons, read_legacy_dimensions,
    read_legacy_weldment_table_lines, read_legacy_weldment_table_text, read_print_line_weights,
    read_scene_lights, read_sheet_format_lines, read_sheet_format_text, read_sketch_bitmap,
    read_tables_xml, read_view_buckets, read_view_placements, split_line_by_tessellation,
};
pub use drawing_probe::{BinaryClassDeclaration, DrawingBinaryProbe, probe_drawing_binary};
pub use editor::{PropertyValue, ReferenceReplacementReport, SwxEditor};
pub use error::{Error, Result};
pub use svg_writer::{SvgOptions, write_sheet_svg};
pub use types::{
    BoundingEnvelope, Component, Configuration, CutListItem, Document, DocumentType,
    IDENTITY_TRANSFORM, LengthUnit, MassProperties, Sheet, SheetView, VirtualComponent,
};
