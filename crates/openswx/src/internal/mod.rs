//! Internal parsers and low-level binary/XML readers.

pub(crate) mod byte_reader;
pub(crate) mod cmgrhdr_reader;
pub(crate) mod compound_file;
pub(crate) mod cutlist_writer;
pub(crate) mod decompressor;
pub(crate) mod explode;
pub(crate) mod metadata_reader;
pub(crate) mod modern_parser;
pub(crate) mod modern_writer;
pub(crate) mod ole2_parser;
pub(crate) mod oleps_reader;
pub(crate) mod property_writer;
pub(crate) mod reference_reader;
pub(crate) mod reference_writer;
pub(crate) mod rol_codec;
pub(crate) mod sheet_name_reader;
pub(crate) mod stream_store;
pub(crate) mod third_party;
pub(crate) mod xml_readers;
