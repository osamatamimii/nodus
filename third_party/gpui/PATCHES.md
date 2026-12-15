# Our patched GPUI (decision D13)

Stock GPUI can't blur what is behind an element, can't rotate or scale an element, and fades a subtree primitive by primitive. Nodus needs all three everywhere (spec 08, 10, 11), so we keep a small patch set on top of the GPUI that `gpui-kit =0.9.0` uses.

## What is here

| Directory | Crate (crates.io) | Zed crate | Changed |
| --- | --- | --- | --- |
| `gpui-pre/` | `gpui-pre 0.3.11` | `crates/gpui` | scene, style, window, hit testing, the API |
| `gpui-pre-apple/` | `gpui-pre-apple 0.3.11` | `crates/gpui_apple` | Metal renderer and shaders |
| `gpui-pre-macos/` | `gpui-pre-macos 0.3.11` | `crates/gpui_macos` | `render_to_image` in every build, a frame presented with native views |
| `gpui-pre-windows/` | `gpui-pre-windows 0.3.11` | `crates/gpui_windows` | DirectX 11 renderer and HLSL |
| `gpui-pre-wgpu/` | `gpui-pre-wgpu 0.3.11` | `crates/gpui_wgpu` | wgpu renderer and WGSL (Linux, web) |

`gpui-pre 0.3.11` is the gpui-component maintainer's republish of `zed@f816e1f9263e3a8ef63c4baaa02e1441ce1c6038` (2026-11-01), with three small publish-time edits (marked "Modified for gpui-pre" at the top of the file). Each crate was first committed exactly as published (commit "Vendor the five gpui-pre 0.3.11 crates we patch, as published"), so `git diff <that commit> -- third_party/gpui` is the whole patch set. Every file we change says so in a comment ("Nodus patch").

The root `Cargo.toml` swaps them in with `[patch.crates-io]`, keeping their names and version, so `gpui-kit` and `gpui-component` resolve to them and the graph holds one GPUI (`cargo tree -d | grep gpui` is empty). They are excluded from the workspace (`exclude = ["third_party"]`), so `cargo fmt --all` and `cargo clippy --workspace` leave them alone; they keep upstream's own `[lints]`. `rustfmt.toml` here is Zed's, for formatting edits by hand (`rustfmt --edition 2024 <file>`). With our toolchain, clippy finds one pre-existing upstream error (`approx_constant` on `phi()` in `geometry.rs`); it only matters if someone lints the crates directly.

`gpui-pre-apple/vendor/gpui/src/` is a copy of gpui-pre's `scene.rs`, `effect_layer.rs`, `geometry.rs`, `color.rs`, `window.rs` and `platform.rs`: its build script runs cbindgen on them to generate the Metal header. **After changing any of those six files in `gpui-pre/src`, copy them there too.**

The other `gpui-pre-*` crates (platform, util, collections, …) come from crates.io unchanged.

## The API

All of these are on `Styled`, so every `div()` has them, and map 1:1 to CSS:

| CSS | GPUI |
| --- | --- |
| `backdrop-filter: blur(30px) saturate(1.8)` | `.backdrop_blur(px(30.)).backdrop_saturate(1.8)` |
| `backdrop-filter: blur(20px) brightness(1.1) saturate(1.6)` | `.backdrop_blur(px(20.)).backdrop_matrix(ColorMatrix::brightness(1.1).then(&ColorMatrix::saturate(1.6)))` |
| `filter: blur(4px)`, `filter: grayscale(1)` | `.blur(px(4.))`, `.color_matrix(ColorMatrix::grayscale(1.))` |
| `mask-image: linear-gradient(…)` | `.mask(linear_gradient(…))` |
| `mix-blend-mode: multiply` | `.blend_mode(BlendMode::Multiply)` |
| `transform: rotate(3deg)` | `.rotate(radians(3f32.to_radians()))` |
| `transform: translate(4px, 0) rotate(-3deg) scale(1.02)` | `.translate(px(4.), px(0.)).rotate(…).scale(1.02)` (CSS order) |
| `transform-origin: 50% 0` | `.transform_origin(0.5, 0.)` (default: the centre) |
| any `transform` | `.transform(ElementTransform::default().matrix([a, b, c, d, e, f]).origin_px(x, y))` |
| `opacity: 0.5` on a parent (one picture) | `.group_opacity(0.5)` |
| `overflow: hidden` + `border-radius` clipping children to the arcs | `.overflow_hidden().rounded(…).clip_rounded()` |
| `overflow-wrap: anywhere` (also `break-word`; default `normal`) | `.overflow_wrap(OverflowWrap::Anywhere)` |
| `word-break: break-all` (default `normal`) | `.word_break(WordBreak::BreakAll)` |
| a `<textarea>`'s `line-height: 1.55` at 12px (rows 18.6px apart) | `.line_height(px(18.6)).fractional_line_height()` on the field |

`ColorMatrix` has the CSS filter functions: `saturate`, `grayscale`, `sepia`, `brightness`, `contrast`, `invert`, `opacity`, `hue_rotate`; `a.then(&b)` is `a b` in a filter list.

For custom elements: `Window::paint_effect_layer(bounds, corner_radii, &LayerEffects, |window| …)` in paint, and `Window::with_element_transform(bounds, Some(&transform), |window| …)` around the same subtree in prepaint (`div` does both).

Window capture: `Window::render_to_image() -> anyhow::Result<image::RgbaImage>`, in every build (upstream gates it behind `test-support`). It draws the last frame's scene again into an offscreen texture of the drawable's size (device pixels: 2× on Retina) and reads it back; no Screen Recording permission, nothing to pay until it's called (10–30 ms when called, for a 1920×1200 frame). Metal and DirectX 11; wgpu returns an error. It holds only what GPUI draws: not the traffic lights, not a wry webview.

### Rules worth knowing

- **Layout ignores transforms**, as in CSS. The picture moves; the box doesn't.
- **Hit testing follows transforms**, as in CSS: a hitbox inserted under a transform is tested against the pointer mapped back through the inverse (nested transforms compose), and the content masks outside the transform still clip it. What doesn't follow: positions handed to mouse listeners stay in window coordinates, and code that checks `bounds.contains(window.mouse_position())` itself (tooltips, drag sources) tests the untransformed box. Map the position with `ElementTransform::to_matrix(bounds).inverse()` where that matters.
- **Under a transform the content draws untransformed** into a frame-sized texture, then the layer moves it. Content mask clipping happens after the move, but whatever the untransformed content has outside the window isn't drawn. Text and images are rasterized at 1× the device scale before the transform, so a scale above 1 softens them (Chromium does the same for animated transforms). Edges are anti-aliased: the layer reads two clear pixels around what it painted and samples between pixels.
- **`group_opacity` costs a layer only while the opacity is below 1.** `.opacity()` stays GPUI's per-primitive fade, which is free; use it for leaves where nothing overlaps.
- **A layer reads only what its content painted** (the scene tracks the painted extent, shadows included, so a rotated note keeps its shadow and overflowing children).
- **The backdrop blur is clipped to the border box and mirrored at its edges**, which is what Chromium does for `backdrop-filter`: colour from outside the panel doesn't bleed in.
- **`clip_rounded` is opt-in.** zed#63794 gives every rounded box with `overflow: hidden` a layer; gpui-component rounds and clips nearly every control, and each layer costs a frame-sized offscreen pass, so we ask for it where a child reaches into a corner.

## The patches

### 1. Effect layers (zed#63773, #63777, #63778, #63779, #63780; #63794 made opt-in)

Origin: the "effect layers" PR stack by mateo-m, closed unmerged on 2026-09-04, head `e343ea6471ce2afdae5603702282301acd2eff70` on `zed@ba6b83f`. #63773 is the core (scene `LayerBegin`/`LayerEnd` batches, `LayerEffects` in `Style`, `Window::paint_effect_layer`, `BlurPlan`), #63777 Metal, #63778 wgpu, #63779 DirectX 11, #63794 the rounded overflow clip, #63780 the variable blur under a gradient mask.

Why: every `backdrop-filter` in Nodus (prompt bar, mic, menus, toasts, selection bar, ink dock, modal backdrops, archive panel) needs a blur of what GPUI already drew behind the element. The stack renders a subtree into its own texture, blurs a downscaled copy of what's under it with two separable Gaussian passes (cost roughly independent of radius), and composites inside the rounded box.

How it was ported: the stack also carries three prerequisite PRs (#63771 isolated layout, #63792 corner shapes, #63793 multi-stop gradients), which we left out; the effect layers' `corner_shapes` went with them, and their shaders use this snapshot's two-stop fills (`prepare_fill_color`/`fill_color` in Metal, `prepare_gradient_color`/`gradient_color` in HLSL and WGSL), with the mask's colours prepared in the vertex shader like a quad's. The snapshot is ~890 commits past the stack's base, and in between the Metal renderer moved from metal-rs to objc2-metal, so `metal_effects.rs` is rewritten for objc2-metal. `background_image` and `background_blend_mode` (also from #63773) came along unchanged. #63781 (drop-shadow filter) is not ported.

Changes we made to the stack:

- A layer reads only the pixels its content painted (`EffectLayer::painted`, filled in by `Scene::pop_effect_layer`), not the box grown by three sigmas, so overflow and shadows survive and small layers stay cheap.
- Layers that read nothing under them (no backdrop, mask or blend mode: plain transforms, group opacity, clips) composite with hardware premultiplied blending and skip the copy of the target.
- The backdrop blur reads only the border box and mirrors at its edges (`BlurParams::edge`), as Chromium does; upstream blurred a padded region with clamped edges, which pulled outside colour into the panel.
- `framebufferOnly` is off on the `CAMetalLayer` in every build (upstream: test builds only), because a backdrop copies the frame out of the drawable.
- The overflow clip of #63794 is opt-in (`clip_rounded`), see above.

### 2. The Metal compiler crash (macOS 27.2, M4)

Symptom: building the `layer_composite` and `variable_blur` pipelines killed `MTLCompilerService` (`XPC_ERROR_CONNECTION_INTERRUPTED`, a SIGSEGV in its LLVM), so GPUI couldn't start. The spike's workaround dropped masks and blend modes.

Root cause, found by compiling variants of the upstream shader with a harness that builds each pipeline from source the way `runtime_shaders` does: the AGX backend compiler crashes when a fragment function that reads a `Background` from a `constant` struct passes it **by value** into the multi-stop gradient code of #63793 (`linear_gradient_color` → `gradient_stop_color`), which walks the colour stops with a data-dependent index (`while (i + 1 < last && t > colors[i + 1].percentage) i++;`, `last` from `stop_count`). Removing just that loop, or making `last` a constant, compiles; so does passing the `Background` as `thread const Background &`. Masks and the 17 blend modes are innocent: with the gradient code present, the composite crashes even without them, and compiles with them once the gradient is fixed.

Fix: our port doesn't take #63793, so the fills the effect shaders call are this snapshot's two-stop ones, which index the stops with constants and get their colours from the vertex stage; both pipelines build (35 ms and 22 ms), with masks, variable blur and all blend modes intact. **If multi-stop gradients are ported later, pass `Background` by `thread const &` to the functions that index its stops** (the shader comment says so too). Worth a Feedback to Apple with the reduced shader.

### 3. Transforms (Nodus)

`LayerEffects::transform: Option<ElementTransform>` (CSS `matrix(a, b, c, d, e, f)` plus a `transform-origin` as fractions and pixels), set by `Styled::transform/rotate/scale/translate/transform_origin`. Paint draws the subtree untransformed into the layer (with a fresh content mask, since the outer masks mean nothing in the layer's space) and the composite maps each target pixel through the inverse into the layer's texture, sampling bilinearly; the box clip, mask and backdrop are evaluated in the layer's space, so a rotated frosted panel blurs inside its turned outline (the stress mode of the example has one). `EffectLayer` carries the device-pixel transform; `LayerComposite` the inverse and the anti-aliasing scale. Prepaint wraps the subtree in `Window::with_element_transform`, which records an `Arc<HitTransform>` chain for each hitbox inserted there; `Frame::hit_test` maps the pointer through it (`hitbox_transforms`, kept in step with `hitboxes` through prepaint reuse and `transact`). `TransformationMatrix` gains `inverse`, `determinant` and `apply_f32`.

### 4. Group opacity (Nodus)

`LayerEffects::group`, set with the opacity by `Styled::group_opacity`. When it's set and the element's opacity is below 1, the element paints through a layer whose composite applies the opacity once (the content inside paints at full opacity), so overlapping children don't show through each other. Combined with a transform it's one layer.

### 5. Window capture (Nodus)

`Window::render_to_image` and the `PlatformWindow::render_to_image` it calls existed upstream behind `test-support`; the patch removes the gates in gpui-pre, gpui-pre-apple, gpui-pre-macos and gpui-pre-windows and documents the method. The renderer's offscreen path goes through the same effect layers.

A capture that came back with a view's page blank (a menu over it, or the large window's panel) was not the capture's doing (track views-polish): in every such shot WebKit hadn't delivered a single snapshot of the board's pages yet (a busy machine starting its processes), so GPUI had nothing to draw there; images inside effect layers capture as they draw, over 50 runs. The test driver now waits for pages' pictures before a shot (`views::swap::pictures_ready`), and a snapshot WebKit fails to take is tried again.

### 6. sRGB colour space (Nodus, track gpui-text)

GPUI's colours are sRGB values, but upstream left the window's `CAMetalLayer` untagged unless a window asks for Display P3, so on a wide-gamut display the window server showed them unconverted and every saturated colour came out more vivid than the same CSS colour in Chromium (`#007aff` reached a P3 screen as `#007aff` instead of Chromium's `#3579fa`). `MetalRenderer::configure_layer` now tags the layer `kCGColorSpaceSRGB` (still Display P3 when `use_display_p3` is set), so macOS converts for the display as it does for a browser. DirectX: a flip-model `B8G8R8A8_UNORM` swap chain is already sRGB (`DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709`); `tag_swap_chain_srgb` sets it explicitly through `IDXGISwapChain3::SetColorSpace1` so Windows' colour management treats it as a browser's. wgpu has no colour-space API: it picks a non-sRGB surface format, so the values reach the compositor as sRGB, which is what Linux compositors and a web canvas assume.

### 7. The system font's weights (Nodus, track gpui-text)

GPUI picked a weight of the system font (`.SystemUIFont`) among the faces font-kit lists for its family, and the family has no Medium: 500 came out Regular, so every 13px label set at 500 was 1–1.5px narrower and lighter than Chromium's, and 600 landed on a face lighter than Chromium's. `AppleTextSystem::font_id` now makes the system font (`.SystemUIFont`, `.AppleSystemUIFont`, `system-ui`, `-apple-system`, `BlinkMacSystemFont`) the way Blink's `MatchSystemUIFont` does: `CTFontCreateUIFontForLanguage(kCTFontUIFontSystem)`, the bold trait from 600 and the italic trait when slanted, then the CSS weight set exactly on the `wght` axis (clamped to the axis), one font per weight and style, with the run's features and fallbacks as before. Variable instances share a PostScript name (400 and 500 are both `.SFNS-Regular`), so the map from a laid-out run's font back to a font id is keyed by the name plus the variation, leaving out the optical size (CoreText sets it from the point size); otherwise a 500 run would come back as Regular and be drawn at 400.

Tracking needed no change: CoreText applies SF's size-specific tracking (`trak`), and so does Chromium on a Mac (its advances come from CoreText), so with the weights right the widths match at every size the app uses. Checked with `crates/nodus-ui/examples/text_metrics.rs` against Electron 44.5.1 (0.9.4's Chromium) at 10.5, 11, 12, 12.5, 13, 14, 15, 17, 20 and 26px in weights 400–700: the largest difference over a 43-character line is 0.065px (Chromium's widths are in 1/64px units). `crates/nodus-ui/tests/text_parity.rs` checks that each weight is a font of its own and is drawn at its weight.

### 8. Font smoothing (Nodus, track gpui-text)

0.9.4's `global.css` sets `-webkit-font-smoothing: antialiased`, so Chromium drew every glyph with plain grayscale coverage. GPUI asks CoreGraphics for font smoothing whenever the user allows it, which thickens the strokes by an amount that depends on the text colour: labels came out visibly bolder (15% more ink on light, 29% on dark). `App::set_font_smoothing(FontSmoothing::Antialiased)` turns it off for every window (`FontSmoothing::PlatformDefault` keeps upstream's behaviour), and the rasterizer then sets `shouldSmoothFonts` off explicitly. nodus-ui sets it in `theme::fonts::register`. Anti-aliasing stays grayscale, as Chromium's is on macOS (no LCD text since 10.14). With it, a label's ink is within 0.1% of Chromium's in both themes, and lines drawn at the same position are pixel-identical (`examples/text_parity.rs` against Electron 44.5.1). Windows has no smoothing to turn off; its subpixel or grayscale choice is unchanged.

### 9. Where text sits: Chromium's layout units and rounding (Nodus, track gpui-text)

Chromium (Blink at device scale, with Skia) lays text out and rounds it differently from GPUI, which put some lines one device pixel (half a point) off and let others drift down a Settings dialog:

- **Line boxes keep their fractional height.** Blink keeps lengths in layout units (1/64 of a device pixel): a `line-height` of 18.2px is 36.390625 device pixels and lines stack that far apart; only what is painted is rounded. GPUI rounded the line height to a device pixel (18.2 → 18) and then rounded every measured text box *up* to a device pixel (18.2 → 18.5). `TextLayout` now keeps the line height in layout units (`layout_unit_floor`) and its width rounded up to layout units (`layout_unit_ceil`, Blink's `SnappedWidth`), and asks for a measured layout that isn't rounded (`Window::request_measured_layout_unsnapped`; other measured elements are unchanged).
- **Text paints from the unrounded origin.** GPUI rounds every box's edges to device pixels after layout; text now starts from the box's origin before that rounding (`Window::unrounded_layout_origin`, from the layout's unrounded absolute origins), as Blink paints text from its layout position.
- **The baseline is Blink's.** `chromium_baseline_offset`: the font's ascent and descent rounded to whole device pixels, the half-leading above the text floored (`CalculateLeadingSpace`), and the baseline rounded to a device pixel, halves up. GPUI centred the unrounded ascent and descent in the line and rounded halves toward zero. Fitted on Electron 44.5.1: the system font at 10.5–26px, eight line heights and four sub-pixel tops, 320 of 320 the same.
- **Glyph positions round as Skia's do**: to the nearest quarter device pixel horizontally and the nearest pixel vertically, halves up (`SkGlyphPositionRoundingSpec`), where GPUI rounded halves toward zero.

`crates/nodus-ui/examples/text_parity.rs` draws a page of text cases that the gpui-text track also drew in Electron (`git show 85fc86a:migration/tracks/gpui-text.md`); every single-line case (sizes 11–26px, eight line heights, fractional tops) is pixel-identical. In the shell scenes, Settings' text lines land where 0.9.4's do; what is left is the boxes' own sub-pixel layout.

### 10. Wrapping, ellipses and min-content as CSS does them (Nodus, track gpui-text)

GPUI wrapped text its own way: a space at the end of a line could push it to wrap, a word too long for its line was always cut, centred rows counted their trailing spaces, its ellipsis dropped punctuation and was placed by its own rules, and a min-content probe got the whole line. Each now follows CSS as Blink implements it (`white-space: normal`):

- **Spaces hang.** A space at the end of a line never makes it wrap (`compute_wrap_boundaries` skips spaces when it measures), and the spaces at a row's end don't count when the row is centred or right-aligned (`RowAlign`).
- **`overflow-wrap` and `word-break`** are text styles: `Styled::overflow_wrap(OverflowWrap::Normal | Anywhere)` and `Styled::word_break(WordBreak::Normal | BreakAll)`, CSS's `normal` by default (upstream behaved like `anywhere`). With `normal`, a word longer than its line overflows it and the line breaks at the next opportunity; `Anywhere` (also CSS's `break-word`, and `word-break: break-word`) breaks it between any two characters when it doesn't fit alone; `BreakAll` may break between any two graphemes. The wrap cache keys on them and on the line limit. `WindowTextSystem::shape_text_wrapped` takes a `WrapStyle`; `shape_text` keeps upstream's signature with CSS's defaults.
- **The ellipsis is Chromium's** (`chromium_ellipsis` in `elements/text.rs`), for `text-overflow: ellipsis` on one line and for `-webkit-line-clamp` (`line_clamp` with `text_ellipsis`). The text is wrapped as usual; when it overflows, or runs past the last line shown, that line keeps what fits before `…`, in the style of the text it follows. For a clamp, the line first loses its trailing spaces and the ellipsis follows its last word when there's room; otherwise characters go from its end, mid-word, until there is. Nothing else is trimmed (GPUI dropped punctuation before the ellipsis). Right-to-left runs come in visual order, so a row's text runs from the smallest byte its glyphs start at to the end of the character at its largest, and what fits is the widths of the glyphs it keeps added up span by span (in left-to-right text, the same one subtraction as before: pixel-identical on ~1,900 cases). In 1.0.32 a row that broke inside an Arabic run took the bytes between the glyphs starting it and the next row, which came in reverse order, and panicked (`byte range starts at 13 but ends at 8`); the effects example lays such rows out in CI.
- **Aligned rows use Blink's numbers.** A clamped last row is centred or right-aligned by the width it was wrapped at, before its end gave way to the ellipsis (`WrappedLine::last_row_align_width`); Blink aligns the line, then truncates it. Centring and right-aligning work in layout units: the row's width rounded up to one, the space left over halved by truncating (`aligned_origin_x`).
- **Min-content is the widest unbreakable piece.** A min-content probe of wrapping text (`AvailableSpace::MinContent`, no known width) wraps it at every opportunity and answers with its widest row (`WrappedLine::widest_row`), so a flex item with text shrinks to its longest word, or to a character with `Anywhere`, where it used to hold its whole line. The probe's layout isn't kept for painting.

On the case page (`examples/text_parity.rs` against Electron 44.5.1), wrapped paragraphs at three widths, centred and right-aligned, a path with `normal`, `anywhere` and `break-all`, six two-line clamps of folder names, a four-line clamp, six one-line ellipses and two min-content flex rows: 69 of 71 cases pixel-identical. The other two are clamps whose first row breaks inside a word: GPUI measures that row inside the whole word's shaping (the kerning across the break included), Blink shapes it apart, and two or three glyphs land in the next quarter-pixel bin (1 and 13 anti-aliased pixels).

### 11. Page zoom (Nodus, track audit-shell)

0.9.4's View › Zoom In, Zoom Out and Actual Size are Chromium's page zoom: the whole page drawn 1.2^level times larger, laid out in a viewport that much smaller. `Window::set_ui_zoom(zoom, cx)` does the same for a GPUI window (`Window::ui_zoom` reads it). The window's `scale_factor` becomes the display's times the zoom, so everything is drawn larger at full resolution, and `viewport_size` and the pointer are divided by it (`Window::read_platform_metrics`, used by `bounds_changed`). Input arrives in the platform's points and is divided by the zoom before dispatch (`PlatformInput::unzoomed`: mouse, scroll positions and pixel deltas, pinch, touch, file drops); the IME's character rectangles go back multiplied by it (`PlatformInputHandler::bounds_for_range`, `character_index_for_point`). At 1.0, the default, nothing changes. Window-control hit testing follows, as it reads the last pointer position.

### 12. Custom cursors (Nodus, track gpui-polish)

GPUI's `CursorStyle` had no `move`, no `cell` and no image cursors, which the ink layer needs (spec 11 INKUI-016/017: the pointer tool shows `move` over a stroke; the eraser is `cursor: url(<20×20 SVG circle>) 10 10, cell`).

- `CursorStyle::Move` (CSS `move`) and `CursorStyle::Cell` (CSS `cell`). macOS has no public `NSCursor` for either; Chromium (as WebKit before it) gets them from CoreCursor, an `NSCursor` subclass whose `_coreCursorType` names a system cursor (39 is the four-way move arrow, 41 the cell plus), and so does the patch (`gpui-pre-macos/src/cursor.rs`), so they are the same pictures 0.9.4 showed. Windows: `IDC_SIZEALL` for `move`, as Chromium; `IDC_CROSS` for `cell`.
- `CursorStyle::Custom(CustomCursor)`: `CustomCursor::register(CursorImage { size, hotspot, bitmaps, fallback })` registers an image once (bitmaps at one or more display scales, straight sRGB RGBA) and returns a `Copy` handle, so `CursorStyle` stays `Copy + Eq + Hash`. macOS makes an `NSCursor` over an `NSImage` holding every bitmap (AppKit picks the one for the display), sized in points with the hotspot from the top left, as Chromium's `CreateCustomCursor`; Windows makes an `HCURSOR` with `CreateIconIndirect` from the bitmap for the system DPI. Either is made the first time it's shown and kept. Where one can't be made, the image's `fallback` style shows.
- `ns_cursor` in `gpui-pre-macos/src/window.rs` is the old match in `reset_cursor_rects`, moved into a function so an image cursor can fall back to another style.
- `gpui_macos.rs` re-exports `MetalHeadlessRenderer` only with the `bench-support`/`test-support` features, not under `cfg(test)`, so `cargo test -p gpui-pre-macos --lib cursor` builds (gpui-apple has the type only with those features).

Linux and web (not vendored, not built for Nodus) match `CursorStyle` exhaustively and would need arms for the three new variants if they're ever built. Checked: `cargo test -p gpui-pre-macos --lib cursor` (the move and cell cursors exist and are 24×24 with the hotspot at 12,12; an image cursor keeps its size, hotspot and both bitmaps), nodus-ui's `ink::cursor` tests (the eraser's SVG at 1× and 2×), and `cargo check -p gpui-pre-windows --target x86_64-pc-windows-msvc`.

### 13. Highlights as CSS draws them: rounded marks, the underline's offset (Nodus, track gpui-polish)

GPUI filled a text run's background over the whole line height with square corners, and put underlines where it computes them from the line box. 0.9.4's highlights are inline elements: ⌘K's snippet marks and the transcript preview's are `mark { border-radius: 3px }`, the diff's changed words 2px, and a search title's matches are underlined `text-underline-offset: 3px` below the baseline (spec 11 SRCH-019/020). Two text styles, so nothing changes for text that doesn't ask:

- `Styled::inline_background_radius(px)` (`TextStyle::inline_background: Option<InlineBackground>`): runs' backgrounds cover the font's content area as Blink's inline boxes do (from Chromium's baseline, `chromium_baseline_offset`, the ascent above and the descent below, each rounded to device pixels) instead of the line height, as a quad with that corner radius. A run that wraps is rounded only where it starts and ends (CSS's default `box-decoration-break: slice`). `paint_run_background` in `text_system/line.rs`.
- `Styled::underline_offset(px)` (`TextStyle::underline_offset: Option<Pixels>`): an underline's top edge sits that far below the row's (Chromium) baseline.

`TextRun`, `HighlightStyle` and `UnderlineStyle` are unchanged: gpui-component builds them as struct literals, so new fields there would break it; the styles are read from the text style in effect when a line paints, and only when one of its runs has a background or an underline.

Checked on `search-results` against 0.9.4's golden, both themes: the snippet's mark covers the same 28 device rows (375–402) with the same rounded ends, and the title's underline the same two rows (364–365; the golden's underline is one CSS pixel thick, though `search.css` asks for 2px).

### 14. Shadows drawn only outside their box (Nodus, track gpui-polish)

CSS clips an outer `box-shadow` to outside the element's border box; GPUI drew the whole blurred rectangle under the element, so a see-through box (0.9.4's frosted menus, rail, prompt bar pill, toasts, selection bar, ink dock, the open archive panel, the capture panel's "N more" pill, a terminal's loading pill) showed its own shadow through its fill, and a backdrop blur blurred it into the panel. `Styled::shadow_outside()` (`Style::box_shadow_outside`) asks for CSS's behaviour: `Window::paint_drop_shadows_clipped(…, outside: true)` marks the `Shadow` primitives `inset: 2`, and the shadow fragment shader (Metal, HLSL, WGSL) multiplies the shadow's coverage by one minus the element's rounded-box coverage (`saturate(0.5 + sdf)`), with the same one-pixel anti-aliased edge as the box. `paint_drop_shadows` keeps its signature (unclipped) for other callers. Opt-in, because a Rust element may carry a shadow for a box drawn by a child with other corners; nodus-ui's `frosted()` sets it for every frosted surface. board-cards' sliced `outer_shadow` (the open archive panel) is now one element with it.

Checked against the goldens: `board-archive-open` (0.41% / 0.40% of the frame; the panel's edges and shadow show no differing pixels, what's left is card text), `capture-recents` (the "N more" pill: 0 pixels differ, both themes), `bar-focused` (the frosted pill: 0.02%).

### 15. Tooltips: laid out at max-content, shown on AppKit's clock (Nodus, track gpui-polish)

- **Layout.** GPUI lays a tooltip (and a drag preview) out as a root with `AvailableSpace::min_size()`. Before patch 10 a min-content probe of text answered its whole line, so that worked; with CSS's min-content (the widest word) every tooltip wrapped one word to a line. Both are now laid out at max-content (`max_content_size` in `window.rs`): as wide as the text, wrapping only at the tooltip's own `max_w`.
- **Timing.** `App::set_tooltip_timing(Some(TooltipTiming))` sets when tooltips without a delay of their own show (an element's `tooltip_show_delay` still wins; `None` keeps upstream's 500 ms). `TooltipTiming::APPKIT` is what 0.9.4's `title` tooltips used on a Mac, since Chromium shows them through AppKit: read from this macOS's `NSToolTipManager` (`_toolTipDelay` is 1.5 s, and `_getDisplayDelay:inQuickMode:forView:` answers 0.5 s while the window's last tooltip left the screen under 0.5 s before, 1.5 s otherwise). The window notes when a tooltip stops being drawn (`tooltip_on_screen`, `tooltip_left_screen`), and `default_tooltip_show_delay` picks the delay when a hover starts.

nodus-ui sets the AppKit timing on macOS (`components::tooltip::init`); off a Mac it keeps 500 ms. The pad's tooltip ("Drag a note onto the board, or click for one beside the pad") now runs on one 320px line and wraps only its last word.

### 16. Native views in step with a frame (Nodus, track views-polish)

Views' pages are native webviews above GPUI's layer (decision D3): when GPUI must draw over one, the page goes transparent and GPUI draws its snapshot instead. Upstream GPUI only answers hit tests for the last frame presented, gives no way to tell a tooltip is up (it inserts no hitbox), and presents frames on its own clock, so the page stepped aside a frame or two after the menu that covered it appeared, and another element's tooltip stayed under a live page. Three small additions:

- `Hitbox::is_hovered_at_in_frame(position, window)`: `is_hovered_at` against the frame being drawn while it draws. Every hitbox of a frame (deferred draws' and the tooltip's included) is inserted in prepaint, so in paint an element knows what will be drawn over it in that same frame.
- `Hitbox::blocks_in_frame(area, window)`: the parts of `area` that later hitboxes blocking the mouse keep from this one in the frame being drawn, each marked `deferred` when a deferred draw (or the prompt, the drag or the tooltip) inserted it. A view's page cuts those holes out of itself where the board's own chrome lies over it, and steps aside for a menu or a modal.
- `Window::tooltip_bounds()`: where the tooltip shown in the frame being drawn is, once tooltips are prepainted (else the last frame's).
- `Window::present_with_native_views()`: the frame being drawn presents in the main thread's Core Animation transaction (`PlatformWindow::set_presents_with_transaction`, the Metal renderer's `presentsWithTransaction` path GPUI already uses while a window resizes), so changes made to native views while drawing it appear in the same frame instead of one ahead of it. Only frames that change native views ask for it; it costs a wait until the GPU has scheduled the frame. Other platforms present as usual.

  On macOS 14+ frames draw into drawables a `CAMetalDisplayLink` hands out, and those show at the link's target time (two frames on by default) whatever `presentsWithTransaction` says, so a page moved in that frame still showed first. Such a frame now detaches the link and draws into the layer's `nextDrawable`, as upstream's live resize does (`display_layer`), and the link starts again once it's presented (`MacWindow::set_presents_with_transaction`, `relink_after_present`). nodus-ui also asks for it whenever a live page's webview moves on screen (the board panned under it), not only when a page steps aside. Measured on a pan with a live page, recording every composited frame: the page was off its card's edge in 97% of frames, by up to 3–4 pan steps; with the link's drawable presented in the transaction, 62–72%, by one step; detached, in none. The cost: a frame that moves a page waits for a drawable and the GPU (p50 5 → 11–18 ms of main-thread time). Frames drawn per second stayed within about 10%, but while the whole screen was being recorded the card moved on screen 27 times a second against 32–38.

### 17. Next-frame callbacks on demand (Nodus, track final-sweep)

The test driver (decision D11) draws its window by hand (`Window::draw`), since macOS asks a covered window for no frames, and with the display asleep asks no window. But what `on_next_frame` queued only runs when the platform asks for a frame, so a field that takes the focus a frame or two after it appears (the projects grid's rename, the New action box) never got it under the driver, and typing into it went nowhere. `Window::run_next_frame_callbacks(cx)` runs the queue now, as the next frame would before it draws; the driver calls it before each hand-drawn frame. Nothing else calls it.

### 18. Text fields' line height in layout units, on request (Nodus, track merge-wrap)

GPUI rounds a text style's line height to a whole pixel (`TextStyle::line_height_in_pixels`), and gpui-component's text fields lay their rows out by `Window::line_height()`, so a field at 0.9.4's `line-height: 1.55` (18.6px) stacked its rows 19px apart, 0.4px a row further than the textarea's: Chromium keeps a line box's height in its layout units, as patch 9 does for text. `Styled::fractional_line_height()` (`TextStyle::fractional_line_height`) asks for that: under it, `Window::line_height()` is the line height floored to Chromium's layout unit (1/64 of a device pixel, `layout_unit_floor`), not rounded. Each row's baseline still lands on a device pixel (patch 9's `chromium_baseline_offset`, which the fields' rows already go through). Opt-in, since a single-line field centres its one row and GPUI's other users of `line_height()` (scrolling by lines) count in whole pixels. nodus-ui sets it on its multi-line fields whose line height isn't a whole pixel: the merge dialog's Context (18.6px) and instruction (18.85px), the New action's description and prompt, the new view's description, and a note being written (21px times the board's zoom).

Checked against the goldens (dark): merge-ready 0.55% → 0.04%, merge-failed 0.48% → 0.06% (the Context's eight rows within a device pixel of the golden's, where they had drifted up to 9 device pixels lower); actions-new, -drafting and -review, views-new and board-note-editing 0.01–0.03 points closer each, none further.

### 19. Glyphs while the board's zoom changes (Nodus)

The board lays each node out at its zoom (`nodus-ui`'s `board::units`), so during a pinch the text's size changes every frame. Every glyph then missed the atlas, and the rasterizer made a new `CTFont` for each one (`clone_with_font_size`, which re-reads the font's feature and name tables): a zoom frame on the parity world's storefront board took 66–72 ms (p90 ~80), against 5 ms for a pan, and the atlas kept every size it had ever drawn. Two changes:

- **The rasterizer keeps its sized fonts** (`AppleTextSystemState::sized_font`): one per font and size, up to 256 before the map is cleared, so a frame makes one per size it draws instead of one per glyph.
- **Stepped glyph sizes, on request.** `Window::with_stepped_glyph_sizes(Some(n), f)` makes `paint_glyph` inside `f` take its bitmap from the nearest of `n` sizes per doubling (in device pixels) and scale the sprite to the size asked for (the sprite shaders sample linearly on Metal, DirectX and wgpu). The glyph's position and the layout are unchanged; only its bitmap is up to half a step larger or smaller. nodus-ui's `Zoomed` asks for 12 steps (±3%) while the board's zoom is moving and draws the text at its exact size again when the move ends, as Chromium redraws a pinch-zoomed page sharp once the gesture is over. Emoji are left at their size.

The dotted background's quads (up to 40,000 zoomed out) now go in one `Window::paint_layer`, so they share a draw order instead of each going through `BoundsTree::insert`; that was a third of a zoomed-out frame once glyphs were cheap. Patch 20 replaced them with one quad.

Measured with the test driver's `pinch` command (30 steps of 2% out, in, out, in; a fresh copy of the parity world each run, release build, M4): zoom frames 66–72 ms median → 7.2–10.7 ms (p90 ≤ 14 ms; the first pass through a size range rasterizes its steps once), pans 5.3–5.7 → 4.1–4.3 ms. At 68% a card's text drawn stepped is indistinguishable from exact at 1:1.

### 20. The board's dots in one quad (Nodus)

The board painted its dotted background as a quad per dot, every frame: 3,000 at 1:1 in a laptop-sized window, up to 40,000 zoomed out. Each one went through `paint_quad`, the scene's vectors and sort, and the instance buffer, so while a session's card animated, the dots took about a quarter of each frame's CPU time. `Window::paint_dot_grid(bounds, center, gap, radius, color)` paints them as one quad with a new fill, `BackgroundTag::Dots` (4). The gap rides in `gradient_angle_or_pattern_height` and the radius in the first stop's `percentage`, both in device pixels, so `Background` keeps its size. The quad starts on a cell's corner, and each fragment finds the dot in the middle of its own cell (`dot_grid_alpha` in `shaders.metal`, `shaders.hlsl` and `shaders.wgsl`). It draws the box `paint_quad` would have given that dot, with the edges rounded to device pixels the way `round_half_toward_zero` rounds them and corners of `radius`, so the dots look exactly as before. A box that rounds to nothing draws nothing, as an empty quad does. The fill clips to `bounds`. The board's container already clipped the dots there.

Checked by capturing both ways with `render_to_image` (a 900×560 window at 2×, dots at 40% alpha). Zooms of 0.27, 0.3, 0.45, 0.68, 1 and 2.5 at assorted fractional pans, and a group at 50% opacity, came out pixel-identical. At 1.7 and a pan of (5.25, 3.75), one column of dots lands exactly on half a device pixel. Float error then rounds it the other way, one pixel over, as a pan of a millionth of a pixel would. Painting the dots took 0.106 → 0.000 ms a frame at 1:1 and 0.619 → 0.000 ms at 0.3, and a whole frame drawn by hand took 0.125 → 0.012 and 0.729 → 0.004 ms. The WGSL validates with naga 30.0.1 in all three variants (storage, WebGL, subpixel). fxc hasn't compiled the HLSL here; CI's Windows release build compiles it.

### 21. What a frame was drawn for (Nodus)

The board is one view, and each card and note in it is a cached child view (`nodus-ui`'s `board::node_view`), so that a frame drawn for one card's breathing dot or one terminal's output reuses every other node's drawing. A node may read more than the canvas hands it (the app's state, a terminal), so the canvas reuses a node only when it knows nothing else changed. Two accessors tell it:

- `Window::notified_entities()`: the entities notified since the last frame, views and models alike, as `draw` took them from the invalidator (before `mark_view_dirty` widens views to their ancestors and drops models).
- `Window::view_ancestors(entity)`: the views `entity` was drawn inside in the last frame (the dispatch tree's `view_path_reversed`), so a terminal notified inside a card counts as that card's.

Nothing in GPUI reads them; `window.rs` is one of the six files copied into `gpui-pre-apple/vendor/gpui/src/`.

### 22. A press cancels a tooltip waiting to show (Nodus)

A hover schedules a tooltip, and when the delay runs out GPUI shows it if the pointer is still inside the element's bounds. That check can't see what's drawn over the element (upstream's TODO on `handle_tooltip_mouse_move`), and a press dropped only a tooltip already on screen. So clicking the board's Changes button and waiting showed "Show 5 changed files" over the Changes window it had just opened, and the tooltip stayed while the pointer was over the covered button. A press now drops a tooltip still waiting to show as well (`cancel_pending_tooltip` in `elements/div.rs`), as AppKit's does. The next move over the element asks its hitbox, which knows what covers it, before scheduling another.

Measured on the parity world's storefront board with one new session (`bench.py` in the idle-redraw PR; release build, M4, 60 Hz): working and expanded with a spinner line every 100 ms, 111% CPU at 57 frames/s → about 28% at 27 frames/s; collapsed and working or waiting, 101–102% at 49 frames/s → about 15–25% at 20 frames/s (the ambient clock, `components::ambient`). Screenshots of four seeded boards with every node forced through its cache matched the unpatched build pixel for pixel.

### 23. A file dragged in from the OS is the pointer's (Nodus)

The window keeps the last input's modality, and while it's the keyboard, no hitbox is hovered (hover is suppressed under keyboard navigation). A file dragged in from Finder arrives as `FileDropEvent`s, which GPUI turns into mouse moves and a mouse up, but the modality was read from the event before it was turned, so it stayed the keyboard's. While a drag lasts, macOS sends the window no mouse moves of its own. So a file dropped after any key pressed in the window found no drop target: pictures (SHAPE-008) and markdown files (spec 24, DOC-070) dropped on the board did nothing. `Entered`, `Pending` and `Submit` now set the mouse modality, as the moves they become would (`dispatch_event` in `window.rs`, in both copies). Checked with the test driver: Esc, then a drop of a picture and two markdown files on the board, went up where it landed; before, nothing did.

### 24. Foreground tasks wait out a draw on Windows (Nodus)

Symptom: on Windows, Nodus closed with "RefCell already borrowed" (`async_context.rs:66` or `:178`, the borrow begun in `window.rs` inside the frame) when a board with a view's page opened, or when a press made the page go live or take its snapshot. WebView2's COM calls run a modal message loop, so the wake for queued foreground tasks (`WM_GPUI_TASK_DISPATCHED_ON_MAIN_THREAD`) arrived inside the frame, and a task that updated the app found it borrowed.

Fix: `DrawCoordinator` (`gpui-pre-windows/src/events.rs`) also counts the spans that hold the app besides a draw: `run_foreground_task`, the size-move timer's tasks (`handle_timer_msg`, which runs them directly while a window is dragged or resized), and input dispatch (`on_input` in `window.rs`: GPUI draws a dirty window before a key, outside `draw_window`, and that paint places the webviews too). A wake that arrives inside any of them is deferred and posted again as soon as it unwinds (`defer_tasks`, `hold_app`, `AppHoldGuard`, `post_deferred_tasks`); a size-move tick inside one skips its tasks for the next tick. They can nest (a key pumped inside a task's COM call), so it's a depth, not a flag. Nothing changes when no wake re-enters.

### 25. Caption buttons on Windows work under a handled press (Nodus)

Symptom: on Windows, Nodus's minimize, maximize and close buttons did nothing (Win+Up still maximized, File → Exit still quit). The title bar's caption buttons stop the mouse down so it doesn't reach the bar beneath, and `handle_nc_mouse_down_msg` returned as soon as GPUI handled the press, before remembering which caption button it was on, so `handle_nc_mouse_up_msg` had nothing to act on. A left press and release on `HTMINBUTTON`, `HTMAXBUTTON` or `HTCLOSE` now stays the OS's whatever the element under it did with them (`gpui-pre-windows/src/events.rs`).

## Verification

- `crates/nodus-ui/examples/effects.rs` (see `git show 85fc86a:migration/tracks/gpui-fork.md`): frosted panels at blur 30/saturate 1.8 and 20/1.6 over moving cards, a note rotated 3–7° with CoreText-rendered text, a 3° sticker, the pad's sheet turning about its top edge, `group_opacity` beside `.opacity`, hit testing through the rotation (synthetic mouse moves; the window never takes focus), and a capture written to PNG. `EFFECTS_STRICT=1` exits 1 if a check fails; CI runs it on macOS and Windows.
- Metal (M4, 960×600 window at 2×): 60 fps in every mode. GPU time per frame, p50/p95: plain scene with effects 5.4/8.0 ms; stress (6 blurred panels, 23 rotated layers, 2 groups) 7.7/8.8 ms against 4.3/5.3 ms for the same scene with every effect off. CPU per frame (render to end of paint) under 2 ms. Each transform or group layer costs roughly 0.1 ms of GPU at this size (a frame-sized texture clear and store); a region-sized layer texture would need every fragment shader to take an origin offset, which is the next step if boards ever need dozens of them at once.
- wgpu: the effect shaders validate with naga, and a scene with a frosted panel and a rotated, faded note renders correctly through `WgpuHeadlessRenderer` on wgpu's Metal backend.
- DirectX 11: `cargo clippy --target x86_64-pc-windows-msvc` is clean (on macOS, gpui's manifest resource needs an `llvm-rc`; a stand-in that writes an empty file is enough for a check). **fxc hasn't compiled the HLSL yet, nor has it run**: fxc runs only in release builds on Windows (debug builds compile it at runtime with `D3DCompileFromFile`). Every entry point of `shaders.hlsl` and `color_text_raster.hlsl` (26) compiles with DXC 1.9.2609 (`-HV 2016 -WX`, shader model 6.0, its Linux build in an amd64 container), which catches syntax and type errors though not fxc's shader-model-4.1 limits. The CI step builds the example in release on `windows-latest`, which compiles every shader with fxc, then runs it on the runner's adapter (WARP when there's no GPU); until 2026-11-09 it never ran there, as a failing test stopped the job first, so it now runs unless the run is cancelled. It is required on macOS and `continue-on-error` on Windows until it's been seen green. Things to look at if it fails: the `TransformationMatrix` read in `layer_point` follows the sprites' `mul(position, rotation_scale)` convention, and `t1` holds two `StructuredBuffer`s as the rest of the file does.

## Re-applying on a newer snapshot

1. Copy the new `gpui-pre*-<version>` crates from `~/.cargo/registry/src/*/` into `third_party/gpui/`, unchanged, for the five crates above; commit.
2. Re-apply the patch set: `git diff <old vendor commit> <last patch commit> -- third_party/gpui | git apply -3` usually goes through, since gpui-pre republishes Zed's sources nearly verbatim. Where it doesn't, resolve by hand; the "Nodus patch" comments mark every hunk.
3. Copy the six shader-facing sources into `gpui-pre-apple/vendor/gpui/src/`.
4. Build the example, run it (`EFFECTS_STRICT=1`), look at the capture, and run the Metal pipeline check if `shaders.metal` changed: compile `target/*/build/gpui-pre-apple-*/out/stitched_shaders.metal` with `MTLDevice.makeLibrary(source:)` and build every pipeline (a 40-line Swift harness).
5. Check `cargo tree -d | grep gpui` is empty, then the workspace's fmt, clippy (also `--target x86_64-pc-windows-msvc`) and tests.

If Zed merges effect layers upstream, drop patch 1 and keep 3–5 on top of theirs.
