//! Configurable resource limits guarding against hostile or corrupt input.
//!
//! Every potentially unbounded operation in the parser is bounded by one of
//! these limits. Exceeding a limit produces [`Error::LimitExceeded`]; the
//! parser never recurses or allocates without bound.

use crate::error::Error;

/// Resource limits applied while parsing a document.
///
/// The default values are generous enough for ordinary documents while
/// still bounding pathological input. Construct with
/// `Limits::default()` and adjust fields as needed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Limits {
    /// Maximum input size in bytes (checked before parsing starts).
    /// Default: 512 MiB.
    pub max_input_bytes: usize,
    /// Maximum number of indirect references followed while resolving
    /// objects (each `n g R` hop counts once). Guards reference loops
    /// such as `5 0 obj -> 5 0 R`.
    /// Default: 1,000,000.
    pub max_reference_depth: u64,
    /// Maximum depth of the page tree recursion.
    /// Default: 128.
    pub max_page_tree_depth: u32,
    /// Maximum total number of nodes visited while walking the page tree.
    /// Guards inflated `/Count` values and huge Kids arrays.
    /// Default: 100,000.
    pub max_page_tree_nodes: u64,
    /// Maximum number of direct elements in a single array.
    /// Default: 1,000,000.
    pub max_array_elements: usize,
    /// Maximum number of direct entries in a single dictionary.
    /// Default: 100,000.
    pub max_dict_entries: usize,
    /// Maximum length in bytes of a single string or name object.
    /// Default: 64 MiB.
    pub max_string_bytes: usize,
    /// Maximum recursion depth for nested array/dictionary literals in a
    /// single object definition.
    /// Default: 512.
    pub max_nesting_depth: u32,
    /// Maximum decoded size of a single stream (before and after each
    /// filter stage). Default: 256 MiB.
    pub max_stream_bytes: u64,
    /// Maximum cumulative decoded bytes across all streams decoded by
    /// one *operation* on a [`Document`](crate::Document) — a page
    /// render, a text extraction, a rewrite, a read of one page's
    /// content (`page_contents`, `page_operations` and its forms, the
    /// parse included), an `audit_residuals` or `uninspected_data` over
    /// the whole document — plus the object streams the document keeps
    /// cached; document-level lookups between operations (`resolve`,
    /// `deref`) share the same budget. Guards against many small
    /// streams exhausting memory while letting every page of a long
    /// document be processed in turn. A stream decode (and an image's
    /// samples, JPX ones included) counts the larger of the bytes it read
    /// and the bytes it delivered, so data that decodes to almost nothing
    /// still costs its reading. A font the operation already
    /// loaded (up to 64 MiB of them are kept, per set of limits) is not
    /// decoded again and so does not count again. A rendered image's
    /// (or soft mask's) decoded samples count, JPX ones included, each
    /// time the image is decoded — an inline image's too, although its
    /// data is part of its content stream's bytes. So do the image
    /// samples a redaction or region edit decodes, each time; such a call
    /// (inspection, edit and output rewrite) is one operation. And so do
    /// the rows each trial decode delivers when finding where an inline
    /// CCITT image ends, kept or discarded (the whole image must fit
    /// before a trial), and the bytes the one inflate that finds where
    /// an inline FlateDecode image ends delivers. So does an indirect
    /// object an operation reads from the file again, by the bytes
    /// lexed or the estimated size of what was built, the larger (a
    /// stream's data aside: it is charged when decoded), or for an
    /// object-stream member its estimated size: the first
    /// read of each is free, and so is a read of under 4 KiB. The
    /// resources and resource-category dictionaries a lookup reads are
    /// kept for the operation (up to 16 MiB of them); rendering and text
    /// extraction keep the annotations, XObjects, patterns and the
    /// resources named by `gs`, `sh` and `BDC` they use (in a cache of
    /// about 64 MiB, one object larger than that kept until another
    /// replaces it), and parse a colour space selected by name once
    /// each time the resources change (256 at most at a time). Default:
    /// 1 GiB.
    pub max_total_decoded_bytes: u64,
    /// Maximum number of filters in a `/Filter` array. Default: 8.
    pub max_filter_chain: usize,
    /// Maximum entries in a single object stream (`/N`). Default: 10,000.
    pub max_objstm_entries: usize,
    /// Maximum byte range of an object stream's object list (`/First` +
    /// header + body). Default: 64 MiB.
    pub max_objstm_bytes: usize,
    /// Maximum `n g obj` definitions the recovery scan
    /// (`Document::from_bytes_recovering`) will register. Default:
    /// 1,048,576.
    pub max_recovery_objects: usize,
    /// Maximum number of parsed content-stream operations per page.
    /// Default: 1,000,000. The page's own content streams are parsed
    /// with the limits of the [`crate::Document`] (set when it is
    /// opened); form XObjects, patterns, Type 3 glyphs and annotation
    /// appearances with the limits of the render or extraction call.
    pub max_operations: usize,
    /// Maximum operands waiting for an operator in the content-stream
    /// operand stack. Default: 1,000.
    pub max_operand_stack: usize,
    /// Maximum `q` (gsave) stack depth in a content stream.
    /// Default: 1,024.
    pub max_gsave_depth: usize,
    /// Maximum rendered output dimension (width or height) in pixels.
    /// Default: 16,384.
    pub max_render_pixels: u32,
    /// Maximum total rendered pixels (width × height). Default: 64 Mi.
    pub max_render_total_pixels: u64,
    /// Maximum bytes for the rendered pixel buffer (RGBA8).
    /// Default: 256 MiB.
    pub max_render_buffer_bytes: u64,
    /// Maximum number of path construction elements (m/l/c/v/y/h/re
    /// segment endpoints) accumulated in one painting path. Guards
    /// against pathological path input. Default: 100,000.
    pub max_path_elements: usize,
    /// Maximum depth of `Do`-invoked Form XObjects (a Form that `Do`s
    /// another Form counts one level; so do a transparency group, a
    /// soft mask's group, an annotation appearance and a Type 3 glyph
    /// procedure). Guards self-referential and deeply nested forms.
    /// Default: 48.
    ///
    /// Each level is a native stack frame chain: measured at about
    /// 5 KiB per level in release builds and 25 KiB in debug builds on
    /// the costliest path (a soft mask's group), so the default fits a
    /// 2 MiB thread stack in debug builds and wasm32's 1 MiB in
    /// release. Raise it only with a larger stack.
    pub max_xobject_depth: u32,
    /// Maximum total number of `Do` invocations processed while
    /// rendering one page (Forms and images together). Bounds sibling
    /// fan-out that a depth cap alone cannot stop. Default: 10,000.
    pub max_xobject_invocations: u64,
    /// Maximum tiling-pattern cell executions on one page (§8.7.3).
    /// A fill with few tiles runs the cell content once per tile; a
    /// dense tiling renders one step of the tiling once — the cell and
    /// each neighbour whose `/BBox` overlaps into it — and resamples it
    /// per device pixel. Every execution counts here, whichever way.
    /// Default: 4,096.
    pub max_pattern_tiles: u64,
    /// Maximum triangles one mesh shading (§8.7.4.5, types 4–7) may
    /// rasterise: free-form and lattice meshes beyond it are refused,
    /// patch meshes reduce their subdivision to stay under it.
    /// Default: 500,000.
    pub max_shading_triangles: u64,
    /// Objects composited individually inside knockout transparency
    /// groups (§11.4.8) per page; each costs two page-sized passes.
    pub max_knockout_objects: u64,
    /// Maximum width or height of an image XObject in samples.
    /// Default: 16,384.
    pub max_image_dimension: u32,
    /// Maximum total samples (width × height) of a single image.
    /// Default: 64 Mi.
    pub max_image_total_samples: u64,
    /// Maximum decoded bytes for a single image's sample data.
    /// Default: 256 MiB.
    pub max_image_bytes: u64,
    /// Maximum total character codes processed by text-showing
    /// operators on one page — `Tj`/`TJ`/`'`/`"` all count here, so a
    /// single huge string or many small strings both hit the cap.
    /// Default: 1,000,000.
    pub max_text_codes: u64,
    /// Maximum cumulative UTF-8 bytes of resolved Unicode text stored
    /// in an [`crate::extract_text`] result for one page. Counted per
    /// `CharInfo` before it is pushed — a mapping repeated many times
    /// (split `Tj`s, `TJ` segments, repeated Form invocations) cannot
    /// evade the budget because each occurrence adds its own bytes.
    /// Default: 8 MiB.
    pub max_extracted_unicode_bytes: u64,
    /// Maximum indirect objects emitted by one [`crate::rewrite`] call.
    /// Bounds the old→new reference map and the output buffer together.
    /// Default: 200,000.
    pub max_output_objects: usize,
    /// Maximum total bytes emitted by one [`crate::rewrite`] call —
    /// checked *while* writing, so a huge output fails partway through
    /// without allocating the whole buffer first. Streams travel
    /// encoded, so the cap applies to encoded bytes.
    /// Default: 2 GiB.
    pub max_output_bytes: u64,
    /// Maximum depth of the reference-walk recursion inside
    /// [`crate::rewrite`]. Genuine indirect cycles (page → /Parent → …)
    /// terminate via the already-numbered map, not the depth cap — this
    /// bounds pathological *direct* container nesting (arrays of
    /// arrays of refs). Default: 512.
    pub max_rewrite_walk_depth: usize,
    /// Maximum annotations an [`crate::edit::Edit`] session may queue.
    /// Bounds the pending list before any object is materialised.
    /// Default: 10,000.
    pub max_edit_annots: u64,
    /// Maximum synthetic objects an [`crate::edit::Edit`] session may
    /// create (annotation dicts, appearance streams, copied `/Annots`
    /// arrays and edited page dicts). Each `/Square` costs three
    /// objects (annot + appearance + array) plus one edited page.
    /// Default: 40,000.
    pub max_edit_objects: u64,
    /// Maximum cumulative bytes of generated appearance-stream bodies
    /// an [`crate::edit::Edit`] session may hold. A `/Square`
    /// appearance is ~80 bytes; this cap stops an unbounded add loop
    /// from growing memory without limit. Default: 16 MiB.
    pub max_edit_annot_bytes: u64,

    /// Maximum `--rect` arguments one `diagnose_redaction` call accepts.
    /// Default: 256.
    pub max_diag_rects: u64,
    /// Maximum reported items (targets + uncertain + blockers) a single
    /// diagnosis may accumulate — bounds the result structure itself.
    /// Default: 100,000.
    pub max_diag_items: u64,
    /// Maximum *other* pages scanned for cross-page resource sharing —
    /// bounds the sharing analysis, not the page itself. Default: 32.
    pub max_diag_share_pages: u64,
    /// Maximum resource entries inspected while looking for cross-page
    /// sharing. Default: 100,000.
    pub max_diag_share_refs: u64,
    /// Maximum cumulative content-stream *executions* inside one
    /// `diagnose_redaction`/`remove_text` walk — every op `run()`
    /// dispatches counts once, whether it is a page-level op, an op
    /// inside a `Do`'d form, an empty `Tj`, or a state change. Bounds
    /// the `max_operations` (per-stream *parse*) ×
    /// `max_xobject_invocations` product to something practical: the
    /// same form invoked 10,000 times costs 10,000× its op count
    /// here. Default: 200,000.
    pub max_diag_exec_ops: u64,
    /// Maximum entries the `show_states` snapshot map may hold —
    /// one entry per page-level *or* form-level show op that ran,
    /// keyed by `(form_path, op_index)`. A snapshot is small (an
    /// `Rc`-shared font + four `f64`s + the key) but unbounded
    /// entries still grow linearly with executed show ops.
    /// Default: 200,000.
    pub max_show_states: u64,
    /// Maximum cumulative bytes of *generated* stream bodies one
    /// `remove_text`/`Edit` call may hold at once — the rewritten
    /// page `/Contents`, every cloned form body, and any other
    /// synthesized stream count against this while they sit in the
    /// overlay *before* `rewrite` emits the final PDF (which has its
    /// own `max_output_bytes`). Distinct from that output cap: a
    /// hundred small clones can fail here long before the writer
    /// limit is reached. Default: 64 MiB.
    pub max_edit_content_bytes: u64,

    /// Maximum findings one `audit_residuals` call may emit —
    /// further findings are dropped and an `AuditIncomplete` records
    /// the truncation. Default: 10,000.
    pub max_audit_findings: u64,
    /// Maximum reference edges followed during the audit's
    /// reachability walk — bounds the BFS over the object graph.
    /// Default: 1,000,000.
    pub max_audit_edges: u64,
    /// Maximum referrers recorded per object — each object's
    /// `referrers` list is capped so a heavily-referenced object
    /// cannot grow unbounded memory. Default: 8.
    pub max_audit_paths: u64,
    /// Maximum container depth followed while scanning one object
    /// for outgoing references (arrays of arrays of refs). Default:
    /// 64.
    pub max_audit_walk_depth: usize,
    /// Maximum container *elements* expanded across the audit's
    /// traversals — every array item / dict entry / name-tree node
    /// or pair examined. Separate from `max_audit_edges`, which
    /// counts only reference edges: a wide array of integers follows
    /// no edge yet still costs work. Default: 4,000,000.
    pub max_audit_elements: u64,
    /// Maximum content-stream operations scanned per page while
    /// looking for marked-content `/ActualText`/`/Alt`/`E`.
    /// Default: 200,000 (same order as `max_diag_exec_ops`).
    pub max_audit_content_ops: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_input_bytes: 512 * 1024 * 1024,
            max_reference_depth: 1_000_000,
            max_page_tree_depth: 128,
            max_page_tree_nodes: 100_000,
            max_array_elements: 1_000_000,
            max_dict_entries: 100_000,
            max_string_bytes: 64 * 1024 * 1024,
            max_nesting_depth: 512,
            max_stream_bytes: 256 * 1024 * 1024,
            max_total_decoded_bytes: 1024 * 1024 * 1024,
            max_filter_chain: 8,
            max_objstm_entries: 10_000,
            max_objstm_bytes: 64 * 1024 * 1024,
            max_recovery_objects: 1 << 20,
            max_operations: 1_000_000,
            max_operand_stack: 1_000,
            max_gsave_depth: 1_024,
            max_render_pixels: 16_384,
            max_render_total_pixels: 67_108_864,
            max_render_buffer_bytes: 256 * 1024 * 1024,
            max_path_elements: 100_000,
            max_xobject_depth: 48,
            max_xobject_invocations: 10_000,
            max_pattern_tiles: 4_096,
            max_shading_triangles: 500_000,
            max_knockout_objects: 4_096,
            max_image_dimension: 16_384,
            max_image_total_samples: 67_108_864,
            max_image_bytes: 256 * 1024 * 1024,
            max_text_codes: 1_000_000,
            max_extracted_unicode_bytes: 8 * 1024 * 1024,
            max_output_objects: 200_000,
            max_output_bytes: 2 * 1024 * 1024 * 1024,
            max_rewrite_walk_depth: 512,
            max_edit_annots: 10_000,
            max_edit_objects: 40_000,
            max_edit_annot_bytes: 16 * 1024 * 1024,
            max_diag_rects: 256,
            max_diag_items: 100_000,
            max_diag_share_pages: 32,
            max_diag_share_refs: 100_000,
            max_diag_exec_ops: 200_000,
            max_show_states: 200_000,
            max_edit_content_bytes: 64 * 1024 * 1024,
            max_audit_findings: 10_000,
            max_audit_edges: 1_000_000,
            max_audit_paths: 8,
            max_audit_walk_depth: 64,
            max_audit_elements: 4_000_000,
            max_audit_content_ops: 200_000,
        }
    }
}

impl Limits {
    /// The default bounds — the same as [`Default::default`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Check that the bounds are usable. The *structural* bounds — those
    /// without which no document at all can be processed (input size,
    /// nesting and reference depth, collection sizes, stream bytes,
    /// operator counts, render buffer, output size) — must be at least
    /// 1; a zero there is a mistake, never a policy. The *feature*
    /// bounds (`max_xobject_depth`, `max_image_dimension`,
    /// `max_pattern_tiles`, the edit / diagnostic / audit budgets, …) may
    /// be 0 to forbid the feature outright and are not checked. Every
    /// entry point that takes a `Limits` calls this first and returns
    /// [`Error::InvalidArgument`] naming the field.
    pub fn validate(&self) -> Result<(), Error> {
        if self.max_input_bytes == 0 {
            return Err(Error::invalid_argument(
                "max_input_bytes",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_reference_depth == 0 {
            return Err(Error::invalid_argument(
                "max_reference_depth",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_page_tree_depth == 0 {
            return Err(Error::invalid_argument(
                "max_page_tree_depth",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_page_tree_nodes == 0 {
            return Err(Error::invalid_argument(
                "max_page_tree_nodes",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_array_elements == 0 {
            return Err(Error::invalid_argument(
                "max_array_elements",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_dict_entries == 0 {
            return Err(Error::invalid_argument(
                "max_dict_entries",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_string_bytes == 0 {
            return Err(Error::invalid_argument(
                "max_string_bytes",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_nesting_depth == 0 {
            return Err(Error::invalid_argument(
                "max_nesting_depth",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_stream_bytes == 0 {
            return Err(Error::invalid_argument(
                "max_stream_bytes",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_total_decoded_bytes == 0 {
            return Err(Error::invalid_argument(
                "max_total_decoded_bytes",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_filter_chain == 0 {
            return Err(Error::invalid_argument(
                "max_filter_chain",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_objstm_entries == 0 {
            return Err(Error::invalid_argument(
                "max_objstm_entries",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_objstm_bytes == 0 {
            return Err(Error::invalid_argument(
                "max_objstm_bytes",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_operations == 0 {
            return Err(Error::invalid_argument(
                "max_operations",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_operand_stack == 0 {
            return Err(Error::invalid_argument(
                "max_operand_stack",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_gsave_depth == 0 {
            return Err(Error::invalid_argument(
                "max_gsave_depth",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_render_pixels == 0 {
            return Err(Error::invalid_argument(
                "max_render_pixels",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_render_total_pixels == 0 {
            return Err(Error::invalid_argument(
                "max_render_total_pixels",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_render_buffer_bytes == 0 {
            return Err(Error::invalid_argument(
                "max_render_buffer_bytes",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_path_elements == 0 {
            return Err(Error::invalid_argument(
                "max_path_elements",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_text_codes == 0 {
            return Err(Error::invalid_argument(
                "max_text_codes",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_extracted_unicode_bytes == 0 {
            return Err(Error::invalid_argument(
                "max_extracted_unicode_bytes",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_output_objects == 0 {
            return Err(Error::invalid_argument(
                "max_output_objects",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_output_bytes == 0 {
            return Err(Error::invalid_argument(
                "max_output_bytes",
                "a bound of 0 would refuse every document",
            ));
        }
        if self.max_rewrite_walk_depth == 0 {
            return Err(Error::invalid_argument(
                "max_rewrite_walk_depth",
                "a bound of 0 would refuse every document",
            ));
        }
        Ok(())
    }

    /// Set `max_input_bytes` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_input_bytes(mut self, value: usize) -> Self {
        self.max_input_bytes = value;
        self
    }

    /// Set `max_reference_depth` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_reference_depth(mut self, value: u64) -> Self {
        self.max_reference_depth = value;
        self
    }

    /// Set `max_page_tree_depth` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_page_tree_depth(mut self, value: u32) -> Self {
        self.max_page_tree_depth = value;
        self
    }

    /// Set `max_page_tree_nodes` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_page_tree_nodes(mut self, value: u64) -> Self {
        self.max_page_tree_nodes = value;
        self
    }

    /// Set `max_array_elements` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_array_elements(mut self, value: usize) -> Self {
        self.max_array_elements = value;
        self
    }

    /// Set `max_dict_entries` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_dict_entries(mut self, value: usize) -> Self {
        self.max_dict_entries = value;
        self
    }

    /// Set `max_string_bytes` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_string_bytes(mut self, value: usize) -> Self {
        self.max_string_bytes = value;
        self
    }

    /// Set `max_nesting_depth` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_nesting_depth(mut self, value: u32) -> Self {
        self.max_nesting_depth = value;
        self
    }

    /// Set `max_stream_bytes` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_stream_bytes(mut self, value: u64) -> Self {
        self.max_stream_bytes = value;
        self
    }

    /// Set `max_total_decoded_bytes` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_total_decoded_bytes(mut self, value: u64) -> Self {
        self.max_total_decoded_bytes = value;
        self
    }

    /// Set `max_filter_chain` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_filter_chain(mut self, value: usize) -> Self {
        self.max_filter_chain = value;
        self
    }

    /// Set `max_objstm_entries` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_objstm_entries(mut self, value: usize) -> Self {
        self.max_objstm_entries = value;
        self
    }

    /// Set `max_objstm_bytes` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_objstm_bytes(mut self, value: usize) -> Self {
        self.max_objstm_bytes = value;
        self
    }

    /// Set `max_recovery_objects` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_recovery_objects(mut self, value: usize) -> Self {
        self.max_recovery_objects = value;
        self
    }

    /// Set `max_operations` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_operations(mut self, value: usize) -> Self {
        self.max_operations = value;
        self
    }

    /// Set `max_operand_stack` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_operand_stack(mut self, value: usize) -> Self {
        self.max_operand_stack = value;
        self
    }

    /// Set `max_gsave_depth` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_gsave_depth(mut self, value: usize) -> Self {
        self.max_gsave_depth = value;
        self
    }

    /// Set `max_render_pixels` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_render_pixels(mut self, value: u32) -> Self {
        self.max_render_pixels = value;
        self
    }

    /// Set `max_render_total_pixels` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_render_total_pixels(mut self, value: u64) -> Self {
        self.max_render_total_pixels = value;
        self
    }

    /// Set `max_render_buffer_bytes` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_render_buffer_bytes(mut self, value: u64) -> Self {
        self.max_render_buffer_bytes = value;
        self
    }

    /// Set `max_path_elements` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_path_elements(mut self, value: usize) -> Self {
        self.max_path_elements = value;
        self
    }

    /// Set `max_xobject_depth` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_xobject_depth(mut self, value: u32) -> Self {
        self.max_xobject_depth = value;
        self
    }

    /// Set `max_xobject_invocations` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_xobject_invocations(mut self, value: u64) -> Self {
        self.max_xobject_invocations = value;
        self
    }

    /// Set `max_pattern_tiles` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_pattern_tiles(mut self, value: u64) -> Self {
        self.max_pattern_tiles = value;
        self
    }

    /// Set `max_knockout_objects` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_knockout_objects(mut self, value: u64) -> Self {
        self.max_knockout_objects = value;
        self
    }

    /// Set `max_shading_triangles` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_shading_triangles(mut self, value: u64) -> Self {
        self.max_shading_triangles = value;
        self
    }

    /// Set `max_image_dimension` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_image_dimension(mut self, value: u32) -> Self {
        self.max_image_dimension = value;
        self
    }

    /// Set `max_image_total_samples` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_image_total_samples(mut self, value: u64) -> Self {
        self.max_image_total_samples = value;
        self
    }

    /// Set `max_image_bytes` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_image_bytes(mut self, value: u64) -> Self {
        self.max_image_bytes = value;
        self
    }

    /// Set `max_text_codes` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_text_codes(mut self, value: u64) -> Self {
        self.max_text_codes = value;
        self
    }

    /// Set `max_extracted_unicode_bytes` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_extracted_unicode_bytes(mut self, value: u64) -> Self {
        self.max_extracted_unicode_bytes = value;
        self
    }

    /// Set `max_output_objects` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_output_objects(mut self, value: usize) -> Self {
        self.max_output_objects = value;
        self
    }

    /// Set `max_output_bytes` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_output_bytes(mut self, value: u64) -> Self {
        self.max_output_bytes = value;
        self
    }

    /// Set `max_rewrite_walk_depth` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_rewrite_walk_depth(mut self, value: usize) -> Self {
        self.max_rewrite_walk_depth = value;
        self
    }

    /// Set `max_edit_annots` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_edit_annots(mut self, value: u64) -> Self {
        self.max_edit_annots = value;
        self
    }

    /// Set `max_edit_objects` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_edit_objects(mut self, value: u64) -> Self {
        self.max_edit_objects = value;
        self
    }

    /// Set `max_edit_annot_bytes` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_edit_annot_bytes(mut self, value: u64) -> Self {
        self.max_edit_annot_bytes = value;
        self
    }

    /// Set `max_diag_rects` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_diag_rects(mut self, value: u64) -> Self {
        self.max_diag_rects = value;
        self
    }

    /// Set `max_diag_items` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_diag_items(mut self, value: u64) -> Self {
        self.max_diag_items = value;
        self
    }

    /// Set `max_diag_share_pages` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_diag_share_pages(mut self, value: u64) -> Self {
        self.max_diag_share_pages = value;
        self
    }

    /// Set `max_diag_share_refs` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_diag_share_refs(mut self, value: u64) -> Self {
        self.max_diag_share_refs = value;
        self
    }

    /// Set `max_diag_exec_ops` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_diag_exec_ops(mut self, value: u64) -> Self {
        self.max_diag_exec_ops = value;
        self
    }

    /// Set `max_show_states` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_show_states(mut self, value: u64) -> Self {
        self.max_show_states = value;
        self
    }

    /// Set `max_edit_content_bytes` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_edit_content_bytes(mut self, value: u64) -> Self {
        self.max_edit_content_bytes = value;
        self
    }

    /// Set `max_audit_findings` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_audit_findings(mut self, value: u64) -> Self {
        self.max_audit_findings = value;
        self
    }

    /// Set `max_audit_edges` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_audit_edges(mut self, value: u64) -> Self {
        self.max_audit_edges = value;
        self
    }

    /// Set `max_audit_paths` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_audit_paths(mut self, value: u64) -> Self {
        self.max_audit_paths = value;
        self
    }

    /// Set `max_audit_walk_depth` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_audit_walk_depth(mut self, value: usize) -> Self {
        self.max_audit_walk_depth = value;
        self
    }

    /// Set `max_audit_elements` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_audit_elements(mut self, value: u64) -> Self {
        self.max_audit_elements = value;
        self
    }

    /// Set `max_audit_content_ops` (see the field's documentation and [`Limits::validate`]).
    #[must_use]
    pub fn with_max_audit_content_ops(mut self, value: u64) -> Self {
        self.max_audit_content_ops = value;
        self
    }
}
