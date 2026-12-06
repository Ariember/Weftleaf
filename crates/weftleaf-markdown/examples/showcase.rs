//! Standalone GPUI showcase application for `weftleaf-markdown`.
//!
//! Run independently with:
//! ```bash
//! cargo run -p weftleaf-markdown --example showcase -- --theme light --sample 0
//! cargo run -p weftleaf-markdown --example showcase -- --theme dark --sample 2
//! ```

use gpui_kit::{
    AppContext as _, Bounds, Context, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TitlebarOptions, Window, WindowBounds, WindowOptions, div, px, size,
};
use weftleaf_markdown::theme::radius;
use weftleaf_markdown::{MarkdownDocument, MarkdownTheme, MarkdownView, MermaidDisplayMode};

struct SampleDoc {
    tab_label: &'static str,
    title: &'static str,
    markdown: &'static str,
}

const SAMPLES: &[SampleDoc] = &[
    SampleDoc {
        tab_label: "概率例题",
        title: "二元对称信道-重复码后验概率例题",
        markdown: r#"---
aliases:
  - 000与111的后验概率
  - 收到0 01 010的后验概率
tags: [信息论, BSC, 贝叶斯公式, 例题]
---

# 二元对称信道：重复码后验概率例题

> [!abstract] 题目
> 信源只会以相同的先验概率发送两个码字 $x_1 = 000$、$x_2 = 111$；每一位经过误码率为 $P$ 的二元对称无记忆信道。接收端逐步收到 `0`、`01`、`010`，分别求原消息是 $x_1$ 与 $x_2$ 的后验概率，并计算累计非平均互信息。

## 1. 原始条件

$$
q(x_1) = q(x_2) = \frac{1}{2}, \quad x_1 = 000, \quad x_2 = 111.
$$

对每个比特：

$$
p(\text{接收正确}) = 1 - P, \qquad p(\text{接收错误}) = P.
$$

假设 $0 < P < 1$ 且各次比特错误独立。

解题所用的[[贝叶斯公式]]：

$$
\boxed{p(x_i \mid y) = \frac{p(y \mid x_i) q(x_i)}{\sum_{k=1}^{2} p(y \mid x_k) q(x_k)}}.
$$

> [!tip] 核心操作
> 由于先验等概 $q(x_1) = q(x_2) = \frac{1}{2}$，在求后验概率时分子分母的先验因子自动约去，只需比较条件似然 $p(y \mid x_i)$。

## 2. 逐步接收与验证代码

当接收到序列 `010`（含 2 个 `0` 与 1 个 `1`）时，后验概率与累计互信息满足：

$$
I(x_1; 010) = \log_2 \frac{p(x_1 \mid 010)}{q(x_1)} = \log_2 \frac{2(1 - P)^2}{(1 - P)^2 + P^2}.
$$

```rust
/// 计算二元对称信道重复码的后验概率 p(x_1 | y)
#[derive(Debug, Clone, Copy)]
pub struct BscChannel {
    pub error_prob: f64,
}

impl BscChannel {
    pub fn posterior_x1(&self, received: &str) -> f64 {
        let zeros = received.bytes().filter(|&b| b == b'0').count() as i32;
        let ones = received.bytes().filter(|&b| b == b'1').count() as i32;
        let l1 = (1.0 - self.error_prob).powi(zeros) * self.error_prob.powi(ones);
        let l2 = self.error_prob.powi(zeros) * (1.0 - self.error_prob).powi(ones);
        l1 / (l1 + l2)
    }
}
```
"#,
    },
    SampleDoc {
        tab_label: "LaTeX",
        title: "原生 GPUI LaTeX 数学排版展示",
        markdown: r#"---
tags: [LaTeX, 数学排版, GPUI, 矢量绘制]
author: Weftleaf Markdown Kit
---

本页全部公式均由纯 Rust `weftleaf-markdown` 排版引擎直接测量与 GPU 绘制，零 WebView、零 JS 运行时。

## 1. 行内公式与基线对齐

设随机变量 $X \sim \mathcal{N}(\mu, \sigma^2)$，当样本均值 $\bar{x} = \frac{1}{n}\sum_{i=1}^n x_i$ 满足 $|\bar{x} - \mu| \le \varepsilon$ 时，根据切比雪夫不等式有 $\Pr(|X - \mu| \ge k\sigma) \le \frac{1}{k^2}$，支持常见集合符号 $\mathbb{R}^n$、$\mathbb{E}[X]$、向量 $\vec{v}$ 与根式 $\sqrt{a^2 + b^2}$。

## 2. 积分、级数与分式

$$
\int_{-\infty}^{+\infty} e^{-\frac{x^2}{2\sigma^2}} \, \mathrm{d}x = \sqrt{2\pi}\sigma, \qquad
\sum_{n=1}^{\infty} \frac{1}{n^2} = \frac{\pi^2}{6}.
$$

## 3. 矩阵、分段函数与多行对齐

$$
A = \begin{pmatrix} \cos\theta & -\sin\theta \\ \sin\theta & \cos\theta \end{pmatrix}, \qquad
f(x) = \begin{cases} \sqrt[3]{x^2 + 1}, & x \ge 0 \\ \frac{-1}{1 + e^{-x}}, & x < 0 \end{cases}
$$

$$
\begin{aligned}
\nabla \cdot \mathbf{E} &= \frac{\rho}{\varepsilon_0} \\
\nabla \times \mathbf{B} - \mu_0 \varepsilon_0 \frac{\partial \mathbf{E}}{\partial t} &= \mu_0 \mathbf{J}
\end{aligned}
$$

> [!example] 盒装定理（\boxed）
> $$
> \boxed{H(X \mid Y) = -\sum_{y \in \mathcal{Y}} p(y) \sum_{x \in \mathcal{X}} p(x \mid y) \log_2 p(x \mid y)}
> $$

## 4. 超长单行公式（块内横向滑动）

一阶 RC 低通滤波器的连续时间传递函数、幅频响应、相频响应及单位冲激响应分别为：

$$
H(s) = \frac{1}{1 + sRC} = \frac{\omega_c}{s + \omega_c}, \quad H(j2\pi f) = \frac{1}{1 + j(f/f_c)}, \quad |H(f)| = \frac{1}{\sqrt{1 + (f/f_c)^2}}, \quad \angle H(f) = -\arctan(f/f_c), \quad h(t) = \omega_c e^{-\omega_c t} u(t)
$$
"#,
    },
    SampleDoc {
        tab_label: "代码高亮",
        title: "多语言代码高亮与完整 Markdown 样式",
        markdown: r#"---
aliases:
  - 代码配色方案
  - 排版组件规范
tags: [SyntaxHighlight, Callouts, Tables, Markdown]
---

支持 ==高亮强调==、**粗体**、*斜体*、~~删除线~~、`行内代码`、上标 E = mc^2^、下标 H~2~O、行内标签 #设计系统、普通链接 [Rust 官网](https://www.rust-lang.org) 与脚注引用[^1]。

## 1. 多语言代码语法高亮

```python
from dataclasses import dataclass
from typing import List

@dataclass
class TokenMetric:
    """统计代码高亮词法分析吞吐量"""
    language: str
    lines: int

def summarize(items: List[TokenMetric]) -> dict[str, int]:
    total = sum(item.lines for item in items)
    return {"languages": len(items), "total_lines": total}
```

```typescript
interface ThemeToken {
  readonly name: string;
  contrastRatio: number;
}

export async function loadPalette(dark: boolean): Promise<ThemeToken[]> {
  const mode = dark ? "weftleaf-night" : "weftleaf-ink";
  console.info(`Loaded palette: ${mode}`);
  return [{ name: mode, contrastRatio: 12.6 }];
}
```

```sql
-- FTS5 词法索引查询示例
SELECT s.relative_path, bm25(chunks_fts) AS rank
FROM chunks_fts
JOIN sources s ON s.id = chunks_fts.source_id
WHERE chunks_fts MATCH '贝叶斯公式'
ORDER BY rank ASC
LIMIT 20;
```

```json
{
  "component": "weftleaf-markdown",
  "zero_webview": true,
  "languages_supported": 20,
  "math_engine": "native-tex-box"
}
```

## 2. Callout 家族与引用

> [!note] 架构说明
> `weftleaf-markdown` 仅依赖 `gpui-kit` 与 `pulldown-cmark`，内置全部矢量 SVG 图标，可直接整体迁移至任意 GPUI 桌面应用。

> [!warning] 隐私与安全边界
> 原始 HTML 绝不执行，远程图片默认绝不自动联网加载，保证离线知识库零泄露。

> [!danger] 避免反模式
> 切勿在预览渲染层反向改写用户的 Markdown 原文，始终保持原文为唯一事实来源。

> 普通引用块采用柔和的左竖条与浅底色，提供清晰但不喧宾夺主的阅读层次。

## 3. 对齐表格与任务清单

| 模块 | 渲染方式 | 额外依赖 | 估算内存 |
| :--- | :---: | :---: | ---: |
| Markdown 排版 | GPUI 原生内联流 | `pulldown-cmark` | < 2 MiB |
| LaTeX 公式 | 纯 Rust TeX 盒子引擎 | 0 | < 1 MiB |
| 代码高亮 | 状态机词法高亮 | 0 | < 1 MiB |

### 宽表格横向滚动示例

| 滤波器类型 | 阶数 | 传递函数 | 截止频率 | 阻带滚降 | 相移范围 | 通带波纹 | 典型应用场景 |
| :--- | :---: | :--- | :---: | :---: | :---: | :---: | :--- |
| 一阶 RC 低通 | 1 | $H(s) = \frac{1}{1 + sRC} = \frac{\omega_c}{s + \omega_c}$ | $f_c = \frac{1}{2\pi RC}$ | $-20\text{ dB/dec}$ | $0^\circ \sim -90^\circ$ | 无 | 传感器抗混叠、简单去噪 |
| 二阶巴特沃斯 | 2 | $H(s) = \frac{\omega_c^2}{s^2 + \sqrt{2}\omega_c s + \omega_c^2}$ | $f_c = \frac{\omega_c}{2\pi}$ | $-40\text{ dB/dec}$ | $0^\circ \sim -180^\circ$ | 最大平坦 | 音频分频、测量仪器 |

- [x] 设计并实现独立可迁移 crate `weftleaf-markdown`
- [x] 原生 GPUI LaTeX 行内/块级公式排版与基线对齐
- [x] 20+ 语言代码高亮卡片与一键复制
- [ ] 在真实 Windows 11 浅色与深色主题下人工复核细节

[^1]: 本组件库所有样式令牌均可通过 `MarkdownTheme` 自由定制。
"#,
    },
    SampleDoc {
        tab_label: "Mermaid 流程",
        title: "原生 GPUI Mermaid 流程图与源码切换",
        markdown: r#"---
tags: [Mermaid, 流程图, 零WebView, GPUI]
---

点击卡片右上角 **「图表 / 源码」** 可自由切换查看渲染效果或语法高亮源代码。

```mermaid
flowchart LR
  Editor --> Daemon --> IndexSQLite
```

```mermaid
flowchart LR
  Input["Markdown 原文"] --> Parse["pulldown-cmark 解析"] --> Ast["Block / Inline AST"] --> Math["TeX 盒子排版"] --> Flow["CJK 内联流与表格测宽"] --> Scroll["HorizontalScrollBox 横向滚动"] --> Gpu["GPUI 原生矢量渲染"]
```

```mermaid
flowchart TB
  subgraph client [客户端层]
    GUI["weftleaf.exe (GPUI 桌面端)"]
    CLI["weftleaf-cli.exe (零 GPUI 依赖)"]
  end
  GUI --> IPC["Windows Named Pipe IPC"]
  CLI --> IPC
  IPC --> Check{修订号校验}
  Check -->|一致| Save[("state.sqlite + ReplaceFileW")]
  Check -.->|冲突| Rec([".weftleaf/recovery 保护副本"])
```
"#,
    },
    SampleDoc {
        tab_label: "时序/类/ER",
        title: "时序图 · 类图 · ER 实体关系图",
        markdown: r#"```mermaid
sequenceDiagram
  autonumber
  actor U as 用户
  participant GUI as 桌面编辑器
  participant D as weftleafd 后台
  U->>GUI: 按下 Ctrl+S 保存
  GUI->>+D: save_document(expected_rev)
  alt 修订号匹配
    D-->>GUI: Saved(new_rev)
    Note right of GUI: 异步刷新 FTS5 派生索引
  else 磁盘已被外部修改
    D-->>-GUI: Conflict(recovery_ref)
  end
```

```mermaid
classDiagram
  direction LR
  class MarkdownDocument {
    +frontmatter: Option~Frontmatter~
    +blocks: Vec~Block~
    +parse(input: str) MarkdownDocument
    +has_mermaid() bool
  }
  class MermaidBlockView {
    +default_mode: MermaidDisplayMode
    +render() AnyElement
  }
  MarkdownDocument --> MermaidBlockView : renders
```

```mermaid
erDiagram
  direction LR
  VAULT ||--o{ DOCUMENT : contains
  DOCUMENT ||--o{ LINK : references
  DOCUMENT {
    int source_id PK
    string relative_path
    string blake3_rev
  }
```
"#,
    },
    SampleDoc {
        tab_label: "状态/饼/导图",
        title: "状态图 · 饼图 · 思维导图 · 甘特图 · 诚实回退",
        markdown: r#"```mermaid
stateDiagram-v2
  direction LR
  [*] --> Clean
  Clean --> Dirty : 编辑文本
  Dirty --> Saving : Ctrl+S
  Saving --> Clean : 原子替换成功
  Saving --> Conflict : 修订号冲突
  Conflict --> [*]
```

```mermaid
pie showData
  title 知识库笔记构成示例
  "架构设计" : 42
  "算法与数学" : 28
  "开发日志" : 18
  "工具配置" : 12
```

```mermaid
mindmap
  root((笺织 Weftleaf))
    源码优先
      UTF-8 / BOM / CRLF
      安全原子写入
    原生预览
      LaTeX 数学引擎
      Mermaid 图表引擎
      20+ 语言代码高亮
    本地索引
      SQLite FTS5
      双链与关系图谱
    客户端隔离
      单实例 daemon
      零 WebView
```

```mermaid
gantt
  title Mermaid 原生渲染演进里程碑
  dateFormat YYYY-MM-DD
  section 引擎内核
  AST 与 8 类解析器 :done, p1, 2026-12-01, 2d
  Sugiyama 布局与 GPU 绘制 :active, p2, after p1, 3d
  section 预览交互
  图表/源码自由切换与缩放 :p3, after p2, 2d
  Windows 真机视觉验收 :milestone, m1, after p3, 0d
```

```mermaid
quadrantChart
  title 暂未支持的图表类型示例
  x-axis 低成本 --> 高成本
  y-axis 低收益 --> 高收益
```
"#,
    },
    SampleDoc {
        tab_label: "扩展 / HTML",
        title: "扩展与原始 HTML",
        markdown: include_str!("扩展与原始HTML.md"),
    },
];

struct ShowcaseApp {
    is_dark: bool,
    sample_idx: usize,
    font_size: f32,
    mermaid_mode: MermaidDisplayMode,
    mermaid_gen: u64,
    parsed_docs: Vec<MarkdownDocument>,
    status_toast: Option<String>,
}

impl ShowcaseApp {
    fn new(is_dark: bool, sample_idx: usize, mermaid_mode: MermaidDisplayMode) -> Self {
        let parsed_docs = SAMPLES
            .iter()
            .map(|s| MarkdownDocument::parse(s.markdown))
            .collect();
        Self {
            is_dark,
            sample_idx: sample_idx.min(SAMPLES.len().saturating_sub(1)),
            font_size: 15.5,
            mermaid_mode,
            mermaid_gen: 0,
            parsed_docs,
            status_toast: None,
        }
    }
}

impl Render for ShowcaseApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = MarkdownTheme::for_dark(self.is_dark).with_base_font_size(self.font_size);
        let sample = &SAMPLES[self.sample_idx];
        let doc = &self.parsed_docs[self.sample_idx];

        let entity = cx.entity().downgrade();
        let entity_wiki = entity.clone();
        let entity_tag = entity.clone();
        let entity_copy = entity.clone();

        let md_view = MarkdownView::new(("showcase-md", self.sample_idx), doc, &theme)
            .document_title(sample.title)
            .mermaid_scope(self.sample_idx as u64)
            .mermaid_default_mode(self.mermaid_mode)
            .mermaid_mode_generation(self.mermaid_gen)
            .on_wikilink(move |target, _, cx| {
                let _ = entity_wiki.update(cx, |this, cx| {
                    this.status_toast = Some(format!("点击双链：[[{target}]]"));
                    cx.notify();
                });
            })
            .on_tag(move |tag, _, cx| {
                let _ = entity_tag.update(cx, |this, cx| {
                    this.status_toast = Some(format!("筛选标签：#{tag}"));
                    cx.notify();
                });
            })
            .on_copy_code(move |code, _, cx| {
                let line_cnt = code.lines().count().max(1);
                let _ = entity_copy.update(cx, |this, cx| {
                    this.status_toast = Some(format!("已复制代码片段（{line_cnt} 行）"));
                    cx.notify();
                });
            });

        let bar_bg = theme.surface_subtle;
        let border = theme.border;
        let active_bg = theme.tag_bg;
        let active_fg = theme.tag_text;
        let muted = theme.text_secondary;
        let hover_bg = theme.code_copy_hover_bg;

        let mut tabs = div().flex().flex_row().items_center().gap(px(4.0));
        for (idx, item) in SAMPLES.iter().enumerate() {
            let selected = idx == self.sample_idx;
            tabs = tabs.child(
                div()
                    .id(("tab", idx))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(radius::SM)
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .bg(if selected {
                        active_bg
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .text_color(if selected { active_fg } else { muted })
                    .hover(move |s| s.bg(if selected { active_bg } else { hover_bg }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.sample_idx = idx;
                        this.status_toast = None;
                        cx.notify();
                    }))
                    .child(item.tab_label),
            );
        }

        let controls = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .children(self.status_toast.clone().map(|msg| {
                div()
                    .px(px(9.0))
                    .py(px(3.5))
                    .rounded_full()
                    .bg(theme.tag_bg)
                    .text_size(px(11.5))
                    .text_color(theme.tag_text)
                    .child(SharedString::from(msg))
            }))
            .child(
                div()
                    .id("font-dec")
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(radius::SM)
                    .border_1()
                    .border_color(border)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .text_size(px(12.0))
                    .text_color(theme.text_primary)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.font_size = (this.font_size - 1.0).max(12.0);
                        cx.notify();
                    }))
                    .child("A-"),
            )
            .child(
                div()
                    .id("font-inc")
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(radius::SM)
                    .border_1()
                    .border_color(border)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .text_size(px(12.0))
                    .text_color(theme.text_primary)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.font_size = (this.font_size + 1.0).min(22.0);
                        cx.notify();
                    }))
                    .child("A+"),
            )
            .child(
                div()
                    .id("toggle-mermaid-mode")
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(radius::SM)
                    .border_1()
                    .border_color(border)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_primary)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mermaid_mode = this.mermaid_mode.toggle();
                        this.mermaid_gen = this.mermaid_gen.wrapping_add(1);
                        cx.notify();
                    }))
                    .child(match self.mermaid_mode {
                        MermaidDisplayMode::Diagram => "Mermaid: 切全部源码",
                        MermaidDisplayMode::Source => "Mermaid: 切全部图表",
                    }),
            )
            .child(
                div()
                    .id("toggle-theme")
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(radius::SM)
                    .border_1()
                    .border_color(border)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_primary)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.is_dark = !this.is_dark;
                        cx.notify();
                    }))
                    .child(if self.is_dark {
                        "切换浅色"
                    } else {
                        "切换深色"
                    }),
            );

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.bg)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .px(px(16.0))
                    .py(px(8.0))
                    .bg(bar_bg)
                    .border_b_1()
                    .border_color(border)
                    .child(tabs)
                    .child(controls),
            )
            .child(div().flex_1().min_h_0().w_full().child(md_view))
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut is_dark = false;
    let mut sample_idx = 0usize;
    let mut mermaid_mode = MermaidDisplayMode::Diagram;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--theme" if i + 1 < args.len() => {
                is_dark = args[i + 1].eq_ignore_ascii_case("dark");
                i += 2;
            }
            "--sample" if i + 1 < args.len() => {
                sample_idx = args[i + 1].parse().unwrap_or(0);
                i += 2;
            }
            "--mermaid-mode" if i + 1 < args.len() => {
                if args[i + 1].eq_ignore_ascii_case("source") {
                    mermaid_mode = MermaidDisplayMode::Source;
                }
                i += 2;
            }
            _ => i += 1,
        }
    }

    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(1080.0), px(860.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("weftleaf-markdown · 独立组件展示".into()),
                ..Default::default()
            }),
            focus: true,
            show: true,
            ..Default::default()
        };

        let _ = gpui_kit::open_window(options, cx, |_, cx| {
            cx.new(|_| ShowcaseApp::new(is_dark, sample_idx, mermaid_mode))
        });
    });
}
