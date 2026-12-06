# weftleaf-pdf

独立的 Rust PDF 1.7 导出库。坐标、字号、描边和字体度量均使用 96 dpi 逻辑像素，原点在页面左上，y 轴向下。文字使用基线坐标。写出时统一换算为 PDF point，1 px = 0.75 pt。

## 导出一页文字

```rust
use std::io::Write;
use weftleaf_pdf::*;

fn export(fonts: &FontBook, out: impl Write) -> Result<()> {
    let mut pdf = PdfDocument::new(DocumentMetadata {
        title: "导出示例".into(),
        ..Default::default()
    });
    let page = pdf.add_page(816.0, 1056.0)?;
    let line = fonts.shape_one(TextSpan {
        text: "笺织 · 𝐀𝑥",
        family: "Microsoft YaHei UI",
        fallbacks: &["Cambria Math"],
        weight: 400,
        italic: false,
        color: Color::rgb(0.12, 0.14, 0.13),
        background: None,
        underline: false,
        strikethrough: false,
    }, 16.0)?;
    let baseline = Point { x: 64.0, y: 64.0 + line.metrics().ascent };
    pdf.page_canvas(page)?.text(baseline, &line)?;
    pdf.add_outline("导出示例".into(), 1, page, 64.0)?;
    pdf.finish(fonts, out)
}
```

## 公开接口

下表省略方法的 `self` 参数。几何字段为 `f32`。所有绘制、注释、书签和资源注册操作均返回 `Result`。调用者在后台执行字体索引、整形和输出，并负责将完成的临时文件替换到用户选择的目标路径。

| 类型 | 字段或构造方法 |
| --- | --- |
| `Color` | `r, g, b, a` 为 0 到 1 的非预乘分量。构造方法为 `rgb(r,g,b)`、`rgba(r,g,b,a)`、`hsla(h,s,l,a)`，色相一周为 1。 |
| `Point`、`Size`、`Rect` | 分别为 `{x,y}`、`{width,height}`、`{x,y,width,height}`。 |
| `CornerRadii` | `{tl,tr,br,bl}`，或 `all(radius)`。 |
| `TextSpan<'a>` | `text: &str`、`family: &str`、`fallbacks: &[&str]`、`weight: u16`（100–900）、`italic: bool`、`color: Color`、`background: Option<Color>`、`underline: bool`、`strikethrough: bool`。 |
| `Metrics` | `width, ascent, descent`，后两者为基线上下的距离。 |
| `DocumentMetadata` | `title, author, subject, creator: String`，支持 `Default`。 |
| `PageId`、`ImageId` | 文档内的可复制句柄。 |
| `LinkTarget` | `Uri(String)` 或 `PageDest { page: PageId, y_px: f32 }`。 |
| `PathCmd` | `MoveTo(x,y)`、`LineTo(x,y)`、`QuadTo {ctrl_x,ctrl_y,to_x,to_y}`、`CubicTo {ctrl1_x,ctrl1_y,ctrl2_x,ctrl2_y,to_x,to_y}`、`Close`。 |
| `StrokeStyle` | `width, line_cap, line_join, miter_limit, dash_array, dash_offset`，支持 `Default` 和 `dashed(on,off)`。`LineCap` 取 Butt、Round、Square，`LineJoin` 取 Miter、Round、Bevel。 |
| `PdfError`、`Result<T>` | `Invalid(String)` 携带输入或格式错误，`Io(std::io::Error)` 保留底层 I/O 错误。 |

### 字体和定位

```text
FontBook::system() -> Result<FontBook>
FontBook::empty() -> FontBook
FontBook::add_face(bytes: impl Into<Arc<[u8]>>, index: u32) -> Result<()>
FontBook::shape(spans: &[TextSpan<'_>], size_px: f32) -> Result<ShapedLine>
FontBook::shape_one(span: TextSpan<'_>, size_px: f32) -> Result<ShapedLine>
ShapedLine::metrics() -> Metrics
ShapedLine::fragments(source_bytes: Range<usize>) -> Result<Vec<Rect>>
```

使用同一个 FontBook 进行整形与 finish。fragments 使用拼接后原文的 UTF-8 字节区间，返回相对行基线的矩形。字节边界必须落在码点边界上，部分选中的连字或字簇按整簇给出。创建页面注释时，加上基线原点并应用最终页面变换。

### 画布

以下 `draw` 闭包均接收 `&mut Canvas`，返回 `Result<T>`。作用域方法返回同一个 `Result<T>`。其余方法返回 `Result<()>`。

```text
fill_rect(rect, color)
stroke_rect(rect, color, width)
fill_rounded_rect(rect, radii, color)
stroke_rounded_rect(rect, radii, color, width)
border_left(rect, color, width)
border_top(rect, color, width)
border_bottom(rect, color, width)
line(a: Point, b: Point, color, style: &StrokeStyle)
fill_path(path: &[PathCmd], color)
stroke_path(path: &[PathCmd], color, style: &StrokeStyle)
text(baseline: Point, line: &ShapedLine)
svg_icon(svg: &[u8], rect, color)
image(image: ImageId, rect, radius)
with_clip(rect, draw)
with_rounded_clip(rect, radii, draw)
with_transform(tx, ty, scale_x, scale_y, draw)
with_matrix(matrix: [f32; 6], draw)
with_actual_text(replacement: &str, draw)
```

### 文档

```text
PdfDocument::new(meta: DocumentMetadata) -> PdfDocument
add_page(width_px: f32, height_px: f32) -> Result<PageId>
page_canvas(page: PageId) -> Result<&mut Canvas>
register_jpeg(bytes: Vec<u8>, width: u32, height: u32) -> Result<ImageId>
register_rgba(rgba: Vec<u8>, width: u32, height: u32) -> Result<ImageId>
add_link(page: PageId, rect: Rect, target: LinkTarget) -> Result<()>
add_outline(title: String, level: u8, page: PageId, y_px: f32) -> Result<()>
finish(self, font_book: &FontBook, out: impl Write) -> Result<()>
```

页面可以反复借出以回填总页数。目标点和注释矩形使用页面逻辑坐标。书签按添加顺序和标题层级 1–6 构树，跳级标题归在最近的较浅标题下。

## 输入边界

- 单页每边最多 19,200 px（14,400 pt）。连续模式由调用方先测高并处理超过上限的页面。
- 字体按已整形的字形生成静态 TrueType 子集，可变字重随实例展开。字体嵌入权限在选择和写出时检查。导出依赖可用的可嵌入轮廓字体。
- RGBA 输入为自上而下、紧密排列的直通道 RGBA8；含透明像素时写出单独灰度软遮罩。JPEG 的宽高是编码像素尺寸，绘制时应用 EXIF 方向。
- SVG 入口针对内置矢量图标。Markdown 的分页、图片访问策略、桌面状态及主题设置由上层提供。

## 验证

```powershell
cargo test -p weftleaf-pdf --locked
cargo clippy -p weftleaf-pdf --all-targets --locked -- -D warnings
cargo run --locked -p weftleaf-pdf --example validation -- target/validation-a.pdf
cargo run --locked -p weftleaf-pdf --example validation -- target/validation-b.pdf
python -B crates/weftleaf-pdf/tests/verify_pdf.py target/validation-a.pdf target/validation-b.pdf
```

两页样例使用本机 Windows 字体。验证脚本依赖 PyMuPDF、pypdf、fontTools 和 pdftoppm，分别检查生成的一致性、PDF 结构、精确 Unicode 提取、嵌入子集、导航以及渲染结果。
