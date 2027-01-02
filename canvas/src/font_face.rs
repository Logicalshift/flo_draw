#[cfg(feature = "outline-fonts")] use allsorts::error::{ParseError};
#[cfg(feature = "outline-fonts")] use allsorts::tables::{FontTableProvider};
#[cfg(feature = "outline-fonts")] use std::borrow::{Cow};

use serde::de::{Deserialize, Deserializer, Visitor, SeqAccess, MapAccess};
use serde::ser::{Serialize, SerializeStruct, Serializer};
use serde::de;

use std::fmt;
use std::sync::*;

/// allsorts table provider implementation based on a unsafe (based on lifetime) pointer to a TTF parser face
#[cfg(feature = "outline-fonts")]
pub struct CanvasTableProvider<'a>(&'a ttf_parser::Face<'a>);

#[cfg(feature = "outline-fonts")] 
impl<'b> FontTableProvider for CanvasTableProvider<'b> {
    fn table_data<'a>(&'a self, tag: u32) -> Result<Option<Cow<'a, [u8]>>, ParseError> {
        let table_data = self.0.raw_face().table(ttf_parser::Tag::from_bytes(&tag.to_be_bytes()));
        let table_data = table_data.map(|data| Cow::Borrowed(data));

        Ok(table_data)
    }

    fn has_table<'a>(&'a self, tag: u32) -> bool {
        let table_data = self.0.raw_face().table(ttf_parser::Tag::from_bytes(&tag.to_be_bytes()));
        table_data.is_some()
    }

    fn table_tags(&self) -> Option<Vec<u32>> {
        Some(self.0.raw_face().table_records.into_iter()
            .map(|record| record.tag.0)
            .collect())
    }
}

// Ouroborus doesn't work with #cfg(feature) so we have to duplicate the entire implementation in two modules
#[cfg(not(feature = "outline-fonts"))]
mod canvas_font_face {
    use std::pin::*;
    use std::sync::*;

    ///
    /// Representation of a font face
    ///
    /// This class acquires more features if the `outline-fonts` feature is turned on for
    /// this crate.
    ///
    pub struct CanvasFontFace {
        /// Data for this font face
        data: Arc<Pin<Box<[u8]>>>,
    }

    impl CanvasFontFace {
        #[cfg(not(feature = "outline-fonts"))] 
        #[inline]
        fn borrow_data(&self) -> &Arc<Pin<Box<[u8]>>> {
            &self.data
        }

        ///
        /// Creates a new font by loading the fonts from a slice
        ///
        /// Returns `None` if the font data is invalid
        ///
        pub fn from_slice(bytes: &[u8]) -> Option<Arc<CanvasFontFace>> {
            Self::from_bytes(Vec::from(bytes))
        }

        ///
        /// Creates a new font by loading the fonts from a byte array
        ///
        /// Returns `None` if the font data is invalid
        ///
        pub fn from_bytes(bytes: Vec<u8>) -> Option<Arc<CanvasFontFace>> {
            // Pin the data for this font face
            let data = bytes.into_boxed_slice();
            Some(Arc::new(Self::from_pinned(Arc::new(data.into()), 0)?))
        }

        pub (crate) fn from_pinned(data: Arc<Pin<Box<[u8]>>>, _font_index: u32) -> Option<CanvasFontFace> {
            // Generate the font face
            Some(CanvasFontFace {
                data:       data,
            })
        }

        ///
        /// Retrieves the data bytes for this font
        ///
        pub fn font_data<'a>(&'a self) -> &'a [u8] {
            &***self.borrow_data()
        }
    }
}

#[cfg(feature = "outline-fonts")] 
mod canvas_font_face {
    use super::*;

    use crate::font::*;
    use crate::font_spec::*;
    use crate::font_line_layout::*;

    use allsorts;
    use ttf_parser;
    use itertools::{Itertools};

    use allsorts::tag;
    use allsorts::font::{MatchingPresentation};
    use allsorts::gpos;
    use allsorts::gsub;

    use ouroboros::self_referencing;

    use std::pin::*;
    use std::sync::{Mutex};

    ///
    /// Representation of a font face
    ///
    /// This class acquires more features if the `outline-fonts` feature is turned on for
    /// this crate.
    ///
    #[self_referencing]
    pub struct CanvasFontFace {
        /// Data for this font face
        data: Arc<Pin<Box<[u8]>>>,

        /// Index of this font face within the data
        font_index: u32,

        /// The font face for the data
        #[borrows(data)] #[covariant] ttf_font: ttf_parser::Face<'this>,

        /// The shaper for this font, created on first use and shared by every layout that uses this font face
        shaper: Mutex<ShaperCache>,
    }

    ///
    /// State of the cached shaper for a font face
    ///
    enum ShaperCache {
        /// The shaper has not been created yet
        NotCreated,

        /// The shaper could not be created for this font (eg, because the font has no usable layout tables)
        Unavailable,

        /// The shaper is ready for use
        Ready(CachedShaper),
    }

    ///
    /// A shaper that owns its font data, so that it can be stored and re-used between layouts
    ///
    /// allsorts caches the parsed layout tables (GSUB/GPOS) and glyph lookups in the `Font` type,
    /// so re-using an instance avoids re-parsing the font every time text is laid out.
    ///
    #[self_referencing]
    struct CachedShaper {
        /// The data containing this font
        data: Arc<Pin<Box<[u8]>>>,

        /// The font face (owned by this structure rather than borrowed from `CanvasFontFace`)
        #[borrows(data)] #[covariant] ttf_face: ttf_parser::Face<'this>,

        /// The allsorts shaper, which caches the layout tables
        #[borrows(ttf_face)] #[not_covariant] shaper: allsorts::Font<CanvasTableProvider<'this>>,
    }

    impl CanvasFontFace {
        ///
        /// Creates a new font by loading the fonts from a slice
        ///
        /// Returns `None` if the font data is invalid
        ///
        pub fn from_slice(bytes: &[u8]) -> Option<Arc<CanvasFontFace>> {
            Self::from_bytes(Vec::from(bytes))
        }

        ///
        /// Creates a new font by loading the fonts from a byte array
        ///
        /// Returns `None` if the font data is invalid
        ///
        pub fn from_bytes(bytes: Vec<u8>) -> Option<Arc<CanvasFontFace>> {
            // Pin the data for this font face
            let data = bytes.into_boxed_slice();
            Some(Arc::new(Self::from_pinned(Arc::new(data.into()), 0)?))
        }

        ///
        /// Creates a new font by reading the font at a particular index from the supplied data
        ///
        /// Returns `None` if the font data is invalid
        ///
        #[cfg(feature = "outline-fonts")]
        pub (crate) fn from_pinned(data: Arc<Pin<Box<[u8]>>>, font_index: u32) -> Option<CanvasFontFace> {
            // Load into the TTF parser with scary self-referential data
            let font_face = CanvasFontFaceTryBuilder {
                data:               data,
                font_index:         font_index,
                ttf_font_builder:   |data: &Arc<Pin<Box<[u8]>>>| { ttf_parser::Face::parse(&**data, font_index as _) },
                shaper:             Mutex::new(ShaperCache::NotCreated),
            }.try_build().ok();

            // Generate the font face
            font_face
        }

        ///
        /// Returns all of the fonts in a family
        ///
        #[cfg(feature = "outline-fonts")]
        pub (crate) fn family_from_pinned(data: Arc<Pin<Box<[u8]>>>) -> Vec<CanvasFontFace> {
            let num_fonts = if let Some(num_fonts) = ttf_parser::fonts_in_collection(&**data) { num_fonts } else { 1 };

            (0..num_fonts)
                .into_iter()
                .filter_map(|font_idx| CanvasFontFace::from_pinned(data.clone(), font_idx))
                .collect()
        }

        ///
        /// Retrieves the data bytes for this font
        ///
        pub fn font_data<'a>(&'a self) -> &'a [u8] {
            &***self.borrow_data()
        }
    }

    ///
    /// Measures some text in this font
    ///
    #[cfg(feature = "outline-fonts")]
    pub fn measure_text(font: &Arc<CanvasFontFace>, text: &str, em_size: f32) -> TextLayoutMetrics {
        // Create a layout for the text
        let mut layout = CanvasFontLineLayout::with_font_face(font, em_size);

        // Layout the text and return the measurements
        layout.add_text(text);
        layout.measure()
    }

    #[cfg(feature = "outline-fonts")]
    impl CanvasFontFace {
        ///
        /// Retrieves the TTF font face for this font
        ///
        pub fn ttf_font<'a>(&'a self) -> &'a ttf_parser::Face<'a> {
            self.borrow_ttf_font()
        }

        ///
        /// Retrieves the base font metrics for this font (None if they can't be determined for this font)
        ///
        pub fn base_font_metrics(&self) -> Option<FontMetrics> {
            let font = self.ttf_font();

            // Result is 'None' if the font has no 'units_per_em' value, as that means we don't know how to scale this font
            Some(FontMetrics {
                em_size:            font.units_per_em() as _,
                ascender:           font.ascender() as _,
                descender:          font.descender() as _,
                height:             font.height() as _,
                line_gap:           font.line_gap() as _,
                capital_height:     font.capital_height().map(|h| h as _),
                underline_position: font.underline_metrics().map(|pos| FontLinePosition { offset: pos.position as _, thickness: pos.thickness as _}),
                strikeout_position: font.strikeout_metrics().map(|pos| FontLinePosition { offset: pos.position as _, thickness: pos.thickness as _}),
            })
        }

        ///
        /// Retrieves the font metrics for this font for a given em-size
        ///
        pub fn font_metrics(&self, em_size: f32) -> Option<FontMetrics> {
            Some(self.base_font_metrics()?.with_size(em_size))
        }

        ///
        /// Returns the exact spec for this font face (or none if the name could not be determined)
        ///
        pub fn spec(&self) -> Option<FontSpec> {
            use ttf_parser::name_id;

            let ttf = self.borrow_ttf_font();

            // The names for this font: we prefer the typographic name if it has both a family and typographic name

            // Attempt 1: typographic_family from the TTF for this font
            let family_name = ttf.names().into_iter()
                .filter(|name| name.name_id == name_id::TYPOGRAPHIC_FAMILY)
                .flat_map(|name| name.to_string())
                .next();

            // Attempt 2: family from this font
            let family_name = if let Some(family_name) = family_name { Some(family_name) } else {
                ttf.names().into_iter()
                    .filter(|name| name.name_id == name_id::FAMILY)
                    .flat_map(|name| name.to_string())
                    .next()
            };

            // Attempt 3: search all the fonts in this family for the typographic family name
            let family_name = if let Some(family_name) = family_name { Some(family_name) } else {
                let num_fonts = ttf_parser::fonts_in_collection(self.borrow_data());

                if let Some(num_fonts) = num_fonts {
                    (0..num_fonts).into_iter()
                        .flat_map(|font_idx| ttf_parser::Face::parse(self.borrow_data(), font_idx))
                        .flat_map(|font| font.names().into_iter())
                        .filter(|name| name.name_id == name_id::TYPOGRAPHIC_FAMILY)
                        .flat_map(|name| name.to_string())
                        .next()
                } else {
                    None
                }
            };

            // Attempt 4: search all the fonts in this family for the family name
            let family_name = if let Some(family_name) = family_name { Some(family_name) } else {
                let num_fonts = ttf_parser::fonts_in_collection(self.borrow_data());

                if let Some(num_fonts) = num_fonts {
                    (0..num_fonts).into_iter()
                        .flat_map(|font_idx| ttf_parser::Face::parse(self.borrow_data(), font_idx))
                        .flat_map(|font| font.names().into_iter())
                        .filter(|name| name.name_id == name_id::FAMILY)
                        .flat_map(|name| name.to_string())
                        .next()
                } else {
                    None
                }
            };

            // If this font doesn't have a name associated with it, we can't provide a sensible FontSpec, so return nothing
            let Some(family_name) = family_name else { return None; };

            // Font style: italic, oblique or neither
            let style = if ttf.is_italic() {
                FontStyle::Italic
            } else if ttf.is_oblique() {
                FontStyle::Oblique
            } else {
                FontStyle::Normal
            };

            // Weight, converted to the style we prefer
            let weight = ttf.weight().to_number() as u32;

            // Start as a sans-serif font and apply the style and weight
            let spec = FontSpec::default()
                .with_style(style)
                .with_weight(weight)
                .with_family_name(family_name);

            Some(spec)
        }
    }

    ///
    /// See `allsorts` for what these functions do
    ///
    #[cfg(feature = "outline-fonts")]
    impl CanvasFontFace {
        ///
        /// Creates a TTF font face for this font
        ///
        /// Note that this creates a new shaper every time it is called: use `shape_text` instead
        /// when laying out text so that the shaper can be re-used. Returns `None` if allsorts is
        /// unable to load the font (eg, because it has no usable cmap table).
        ///
        pub fn allsorts_font<'a>(&'a self) -> Option<allsorts::Font<CanvasTableProvider<'a>>> {
            let face            = self.ttf_font();
            let table_provider  = CanvasTableProvider(face);

            allsorts::Font::new(table_provider).ok()
        }

        ///
        /// Shapes some text using this font, re-using the cached shaper for this font face
        ///
        /// The shaper is created on the first call and then kept alive for as long as this font face
        /// is alive. Because allsorts caches the parsed layout tables and glyph lookups in the shaper,
        /// this is much faster than creating a new one for every call (which is what
        /// `allsorts_font` does).
        ///
        /// Returns `None` if the font cannot be shaped (in which case no text will be rendered for
        /// this font, but no panic will occur)
        ///
        pub fn shape_text(&self, text: &str) -> Option<Vec<gpos::Info>> {
            // Fetch the shaper, creating it if this is the first time this font has been used for layout
            let shaper_cache    = &mut *self.borrow_shaper().lock().unwrap_or_else(|poisoned| poisoned.into_inner());

            if let ShaperCache::NotCreated = shaper_cache {
                let font_index  = *self.borrow_font_index();
                let data        = Arc::clone(self.borrow_data());

                let new_shaper  = CachedShaperTryBuilder {
                    data,
                    ttf_face_builder:   move |data: &Arc<Pin<Box<[u8]>>>| ttf_parser::Face::parse(&**data, font_index as _).map_err(|_| ()),
                    shaper_builder:     |ttf_face| allsorts::Font::new(CanvasTableProvider(ttf_face)).map_err(|_| ()),
                }.try_build();

                *shaper_cache = match new_shaper {
                    Ok(shaper)  => ShaperCache::Ready(shaper),
                    Err(())     => ShaperCache::Unavailable,
                };
            }

            // Perform the layout with the cached shaper
            match shaper_cache {
                ShaperCache::Ready(cached_shaper) => {
                    Some(cached_shaper.with_shaper_mut(|shaper| {
                        let glyphs  = shaper.map_glyphs(text, tag::LATN, MatchingPresentation::NotRequired);
                        let shape   = shaper.shape(glyphs, tag::LATN, Some(tag::DFLT), &gsub::Features::Mask(gsub::FeatureMask::default()), None, true);

                        shape.ok().unwrap_or_else(|| vec![])
                    }))
                }

                ShaperCache::NotCreated | ShaperCache::Unavailable => None
            }
        }
    }
}

pub use self::canvas_font_face::*;

impl PartialEq for CanvasFontFace {
    fn eq(&self, other: &CanvasFontFace) -> bool {
        self.font_data().eq(other.font_data())
    }
}

impl fmt::Debug for CanvasFontFace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CanvasFontFace")
         .field("data", &self.font_data())
         .finish()
    }
}

impl Serialize for CanvasFontFace {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
    S: Serializer {
        let mut s = serializer.serialize_struct("CanvasFontFace", 1)?;
        s.serialize_field("data", self.font_data())?;
        s.end()
    }
}

impl<'de> Deserialize<'de> for CanvasFontFace {
    fn deserialize<D>(deserializer: D) -> Result<CanvasFontFace, D::Error>
    where D: Deserializer<'de> {
        // Field deserializer
        enum Field { Data }
        const FIELDS: &'static [&'static str] = &["data"];

        impl<'de> Deserialize<'de> for Field {
            fn deserialize<D>(deserializer: D) -> Result<Field, D::Error>
            where D: Deserializer<'de> {
                struct FieldVisitor;
                impl<'de> Visitor<'de> for FieldVisitor {
                    type Value = Field;

                    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                        formatter.write_str("`data`")
                    }

                    fn visit_str<E>(self, value: &str) -> Result<Field, E>
                    where E: de::Error {
                        match value {
                            "data"  => Ok(Field::Data),
                            _       => Err(de::Error::unknown_field(value, FIELDS)),
                        }
                    }
                }

                deserializer.deserialize_identifier(FieldVisitor)
            }
        }

        // Field visitor
        struct CanvasFontFaceVisitor;
        impl<'de> Visitor<'de> for CanvasFontFaceVisitor {
            type Value = CanvasFontFace;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("struct CanvasFontFace")
            }

            fn visit_seq<V>(self, mut seq: V) -> Result<CanvasFontFace, V::Error>
            where V: SeqAccess<'de> {
                let bytes: Vec<u8>  = seq.next_element()? .ok_or_else(|| de::Error::invalid_length(0, &self))?;
                let data            = bytes.into_boxed_slice();
                let data            = Arc::new(data.into());
                CanvasFontFace::from_pinned(data, 0).ok_or_else(|| de::Error::custom("invalid font data"))
            }

            fn visit_map<V>(self, mut map: V) -> Result<CanvasFontFace, V::Error>
            where V: MapAccess<'de> {
                let mut data: Option<Vec<u8>> = None;
                while let Some(key) = map.next_key()? {
                    match key {
                        Field::Data => {
                            if data.is_some() {
                                return Err(de::Error::duplicate_field("data"));
                            }
                            data = Some(map.next_value()?);
                        }
                    }
                }

                let data            = data.ok_or_else(|| de::Error::missing_field("data"))?;
                let data            = data.into_boxed_slice();
                let data            = Arc::new(data.into());
                CanvasFontFace::from_pinned(data, 0).ok_or_else(|| de::Error::custom("invalid font data"))
            }
        }

        // Deserialize the structure
        deserializer.deserialize_struct("CanvasFontFace", FIELDS, CanvasFontFaceVisitor)
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use serde_json;

    #[cfg(feature = "outline-fonts")]
    #[test]
    fn load_lato() {
        CanvasFontFace::from_slice(include_bytes!("../test_data/Lato-Regular.ttf")).unwrap();
    }

    #[cfg(feature = "outline-fonts")]
    #[test]
    fn load_allsorts() {
        let font = CanvasFontFace::from_slice(include_bytes!("../test_data/Lato-Regular.ttf")).unwrap();
        assert!(font.allsorts_font().is_some());
    }

    #[cfg(feature = "outline-fonts")]
    #[test]
    fn invalid_font_fails_gracefully() {
        // Loading nonsense should return None rather than panicking
        assert!(CanvasFontFace::from_slice(b"not a font").is_none());
    }

    #[test]
    fn serialize_deserialize_font_face() {
        let font    = CanvasFontFace::from_slice(include_bytes!("../test_data/Lato-Regular.ttf")).unwrap();
        let encoded = serde_json::to_string(&font).unwrap();
        let decoded = serde_json::from_str::<Arc<CanvasFontFace>>(&encoded).unwrap();

        assert!(font == decoded);
    }
}
