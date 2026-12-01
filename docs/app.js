/* ==========================================================================
   wordx v0.1.0 Docs — Theme Toggle, Bilingual EN/中文,
   Auto-Cycling Split Hero Stage, Marquee, Sliding Tabs & Scroll Reveals
   ========================================================================== */

(function () {
  'use strict';

  var I18N = {
    en: {
      'nav.inside': 'What’s Inside',
      'nav.architecture': 'Pipeline',
      'nav.reference': 'Reference',
      'nav.comparison': 'Compare',
      'nav.quickstart': 'Quickstart',
      'theme.dark': 'Dark',
      'theme.light': 'Light',
      'hero.kicker': 'DOCX ENGINE · V0.1.0',
      'hero.title': 'Edit Word at <em>byte</em> precision.',
      'hero.subtitle': 'Surgical UTF-8 span patching for .docx manuscripts—preserving native OMML math, Track Changes, and offline Zotero fields intact.',
      'hero.ctaPrimary': 'Quickstart',
      'hero.ctaGithub': 'GitHub ↗',
      'hero.caption': 'Pure Rust · Zero runtime deps · macOS · Windows · Linux',
      'stage.p1': 'Track Changes & Math',
      'stage.p2': 'Offline Zotero',
      'stage.p3': 'Chinese Xref',
      'stage.p4': 'MCP Sandbox',
      'stage.auto': 'Auto-cycling · hover to pause',
      'stage.paused': 'Paused',
      'inside.kicker': '01 / What’s Inside',
      'inside.title': 'Six primitives, zero DOM corruption.',
      'inside.lead': 'Built to edit complex academic manuscripts safely without opening Word or re-serializing XML trees.',
      'cell.c1Title': 'OOXML Span Surgery',
      'cell.c1Desc': 'Indexes UTF-8 byte offsets across body, headers, footers, and notes while skipping textbox Fallback duplicates.',
      'cell.c2Title': 'Native Word OMML Math',
      'cell.c2Desc': 'Compiles inline and display LaTeX into native Word <m:oMath> fractions, delimiters, and right-aligned #(n) equations.',
      'cell.c3Title': 'Offline Zotero Engine',
      'cell.c3Desc': 'Reads zotero.sqlite strictly read-only, injects live ADDIN ZOTERO_ITEM and BIBL fields, and unlinks cleanly for submission.',
      'cell.c4Title': 'Bilingual Thesis Cross-Refs',
      'cell.c4Desc': 'Auto-numbers Figures, Tables, and Equations across Nature Extended Data and Chinese chapter-numbered theses via SEQ/REF fields.',
      'cell.c5Title': 'Sandboxed MCP Server',
      'cell.c5Desc': 'Exposes 50 stdio JSON-RPC tools confined to --allow-dir roots with --toolset scoping and --untrusted-fence isolation.',
      'cell.c6Title': 'Zero-SSD Validation',
      'cell.c6Desc': 'Passthrough ZIP media copy, SHA-256 --if-match locks, single rolling session backup, and pre-write XML/JSON gates.',
      'arch.kicker': '02 / Architecture',
      'arch.title': 'How bytes flow untouched.',
      'arch.lead': 'Every mutation passes strict root, schema, and citation JSON gates before atomic replacement.',
      'ref.kicker': '03 / Reference',
      'ref.title': 'Four workflows, one binary.',
      'ref.lead': 'Copy-ready commands across surgical CLI edits, MCP sandboxing, offline Zotero, and manuscript redlining.',
      'rtab.cli': 'CLI',
      'rtab.mcp': 'MCP Tools',
      'rtab.zotero': 'Zotero Offline',
      'rtab.diff': 'Word Diff',
      'cmp.kicker': '04 / Benchmark & Comparison',
      'cmp.title': 'Engineered against DOM drift.',
      'cmp.lead': 'Why byte-span surgery outperforms full-DOM rewriters on academic .docx files.',
      'bench.s1Label': 'Output Tokens',
      'bench.s1Sub': '71,975 → 33,086 (2.18× fewer)',
      'bench.s2Label': 'Fresh Input Tokens',
      'bench.s2Sub': '306,117 → 272,686 uncached',
      'bench.s3Label': 'Total Wall-Clock',
      'bench.s3Sub': '441.0 s → 408.0 s across 4 tasks',
      'bench.s4Label': 'Checks & Word Open',
      'bench.s4Sub': '5 / 5 macOS Word clean (0 dialogs)',
      'bench.note': 'Controlled 4-task bilingual benchmark (d87f81f, gemini-4-hydrogen-high). Effective cache-weighted input: 472.7k vs 467.6k (−1.1%).',
      'cmp.colFeature': 'Capability',
      'cmp.r1': 'Runtime',
      'cmp.r1w': 'Pure Rust',
      'cmp.r2': 'XML Mutation',
      'cmp.r2w': 'Byte-span',
      'cmp.r3': 'Offline Zotero SQLite',
      'cmp.r4': 'Bilingual Xrefs & OMML',
      'cmp.r5': 'Sandboxed MCP & SHA-256',
      'cmp.dom': 'DOM rewrite',
      'cmp.live': 'Live COM',
      'cmp.sdk': 'SDK wrapper',
      'cmp.partial': 'Partial',
      'cmp.unfiltered': 'Unfiltered',
      'cmp.liveOnly': 'Live only',
      'qs.kicker': '05 / Quickstart & Deploy',
      'qs.title': 'Build once. Deploy anywhere.',
      'qs.installTitle': 'Install & Wire MCP',
      'qs.installDesc': 'Compile the release binary with Cargo and connect any stdio MCP client.',
      'qs.deployTitle': '1-Click Static Hosting',
      'qs.deployDesc': 'Zero Node.js or build step—serve docs/ directly on any free static host.',
      'qs.gh': 'Included <code>.github/workflows/pages.yml</code> deploys <code>docs/</code> automatically on push to <code>main</code>.',
      'qs.cf': 'Connect repo, set Framework preset to <code>None</code>, output directory <code>docs</code>.',
      'qs.vc': 'Import repository, set Root Directory to <code>docs</code>, and deploy with zero build command.',
      'footer.copy': 'WordX v0.1.0 · MIT OR Apache-2.0 · Pure-Rust OOXML',
      'footer.top': 'Top ↑',
      'btn.copy': 'Copy',
      'btn.copied': 'Copied'
    },
    zh: {
      'nav.inside': '核心模块',
      'nav.architecture': '流水线',
      'nav.reference': '参考命令',
      'nav.comparison': '对比',
      'nav.quickstart': '快速开始',
      'theme.dark': '暗色',
      'theme.light': '亮色',
      'hero.kicker': 'DOCX ENGINE · V0.1.0',
      'hero.title': '以<em>字节级</em>精度，手术式编辑 Word。',
      'hero.subtitle': '基于 UTF-8 字节跨度切片原地修订 .docx 手稿——原生 OMML 公式、Track Changes 修订记录与离线 Zotero 域代码分毫不损。',
      'hero.ctaPrimary': '快速开始',
      'hero.ctaGithub': 'GitHub ↗',
      'hero.caption': '纯 Rust · 零运行时依赖 · macOS · Windows · Linux',
      'stage.p1': '修订与公式',
      'stage.p2': '离线 Zotero',
      'stage.p3': '中文交叉引用',
      'stage.p4': 'MCP 沙箱',
      'stage.auto': '自动轮播 · 悬停暂停',
      'stage.paused': '已暂停',
      'inside.kicker': '01 / 核心模块',
      'inside.title': '六大原生能力，零 DOM 破坏。',
      'inside.lead': '专为高复杂度学术手稿打造，无需打开桌面 Word 或重序列化整棵 XML 树。',
      'cell.c1Title': 'OOXML 字节切片手术',
      'cell.c1Desc': '精确索引正文、页眉页脚与注释的 UTF-8 字节偏移，自动跳过文本框 mc:Fallback 冗余副本。',
      'cell.c2Title': 'Word 原生 OMML 公式',
      'cell.c2Desc': '将行内与行间 LaTeX 编译为可编辑 <m:oMath> 分式、自适应括号与 Nature 右对齐 #(n) 公式。',
      'cell.c3Title': '离线 Zotero 引注引擎',
      'cell.c3Desc': '以只读模式读取本地 zotero.sqlite，原生注入 ADDIN ZOTERO_ITEM / BIBL 域，投稿前一键无损脱域。',
      'cell.c4Title': '中英双语论文交叉引用',
      'cell.c4Desc': '基于原生 SEQ / REF 书签域，统一同步 Nature 扩展数据与中文论文分章编号（图 1-2、表 2-1、式(1-2)）。',
      'cell.c5Title': '沙箱化 MCP 服务',
      'cell.c5Desc': '通过 stdio JSON-RPC 提供 50 个工具，支持 --allow-dir 目录白名单、--toolset 裁剪与 --untrusted-fence 围栏。',
      'cell.c6Title': '零闪存损耗验证',
      'cell.c6Desc': 'ZIP 媒体零重压缩透传、SHA-256 --if-match 并发锁、单份滚动会话备份与写前 XML/JSON 门控。',
      'arch.kicker': '02 / 架构流水线',
      'arch.title': '字节如何在无损门控中流转。',
      'arch.lead': '每一次修改均通过根节点一致、Schema 与引注 JSON 三重检验后原子落盘。',
      'ref.kicker': '03 / 参考手册',
      'ref.title': '四套工作流，单一二进制。',
      'ref.lead': '涵盖手术级 CLI 修订、MCP 沙箱、离线 Zotero 同步与文档对比脱敏。',
      'rtab.cli': 'CLI',
      'rtab.mcp': 'MCP 工具',
      'rtab.zotero': '离线 Zotero',
      'rtab.diff': '红线对比',
      'cmp.kicker': '04 / 实测基准与横向对比',
      'cmp.title': '彻底告别全量 DOM 漂移。',
      'cmp.lead': '字节跨度修补与传统全量重序列化方案在学术手稿上的关键差异。',
      'bench.s1Label': '输出 Token 消耗',
      'bench.s1Sub': '71,975 → 33,086（减少 2.18×）',
      'bench.s2Label': '未缓存输入 Token',
      'bench.s2Sub': '306,117 → 272,686（−10.9%）',
      'bench.s3Label': '端到端总耗时',
      'bench.s3Sub': '441.0 s → 408.0 s（4 项双语任务）',
      'bench.s4Label': '校验与 Word 实测',
      'bench.s4Sub': '5 / 5 macOS Word 零弹窗打开',
      'bench.note': '受控 4 任务双语基准（d87f81f，gemini-4-hydrogen-high）。按 0.1× 缓存折算有效输入：472.7k vs 467.6k（−1.1%）。',
      'cmp.colFeature': '核心能力',
      'cmp.r1': '运行时栈',
      'cmp.r1w': '纯 Rust',
      'cmp.r2': 'XML 修改策略',
      'cmp.r2w': '字节切片',
      'cmp.r3': '离线 Zotero SQLite',
      'cmp.r4': '双语交叉引用与 OMML',
      'cmp.r5': 'MCP 沙箱与 SHA-256',
      'cmp.dom': 'DOM 重写',
      'cmp.live': '依赖桌面进程',
      'cmp.sdk': 'SDK 封装',
      'cmp.partial': '部分支持',
      'cmp.unfiltered': '无过滤',
      'cmp.liveOnly': '仅实时会话',
      'qs.kicker': '05 / 快速开始与部署',
      'qs.title': '一次编译，随处运行与免费托管。',
      'qs.installTitle': '安装与接入 MCP',
      'qs.installDesc': '通过 Cargo 编译纯静态 Release 二进制，并配置任意 stdio MCP 客户端。',
      'qs.deployTitle': '一键免费静态部署',
      'qs.deployDesc': '零 Node.js 与构建步骤，可直接将 docs/ 部署至任意静态托管平台。',
      'qs.gh': '仓库已内置 <code>.github/workflows/pages.yml</code>，推送至 <code>main</code> 即自动发布 <code>docs/</code>。',
      'qs.cf': '关联 Git 仓库，Framework preset 选 <code>None</code>，输出目录填 <code>docs</code>。',
      'qs.vc': '导入仓库后将 Root Directory 设为 <code>docs</code>，无需构建命令即可部署。',
      'footer.copy': 'WordX v0.1.0 · MIT OR Apache-2.0 · 纯 Rust 外科手术级 OOXML',
      'footer.top': '顶部 ↑',
      'btn.copy': '复制',
      'btn.copied': '已复制'
    }
  };

  var MARQUEE_ITEMS = {
    en: [
      'UTF-8 Byte-Span PatchSet',
      'Native <m:oMath> Compiler',
      'Offline Zotero SQLite',
      'Track Changes & LCS Diff',
      'Chinese Thesis Cross-Refs',
      'SVG + PNG Blip Figures',
      'Three-Line & Merged Tables',
      '50 Sandboxed MCP Tools',
      'SHA-256 --if-match Lock',
      'Zero Runtime Dependencies'
    ],
    zh: [
      'UTF-8 字节跨度 PatchSet',
      '原生 <m:oMath> 公式编译',
      '离线 Zotero SQLite 读取',
      'Track Changes 与 LCS 对比',
      '中文论文分章交叉引用',
      'SVG + PNG 双态插图',
      '三线表与矩形单元格合并',
      '50 个沙箱化 MCP 工具',
      'SHA-256 --if-match 并发锁',
      '纯 Rust 零运行时依赖'
    ]
  };

  var STAGE_ORDER = ['track', 'zotero', 'xref', 'mcp'];
  var STAGE_PRESETS = {
    track: {
      en: {
        cmd: '$ wordx edit replace-text paper.docx \\\n  --para id:1A2B3C4D \\\n  --old "weak trend" \\\n  --new "eddy $\\psi^{\\mathrm{KE}}$ (*p* < 0.01)" --track',
        out: '✓ PatchSet applied (1 span, root byte-identical)\n✓ <m:oMath> compiled outside <w:ins> · backup synced',
        previewTitle: 'document.xml · Track Changes + OMML',
        previewHtml: '<p>The winter overturning exhibits <span class="w-del">weak trend</span> <span class="w-ins">eddy <span class="w-math">ψ<sup>KE</sup></span> (<em>p</em> &lt; 0.01)</span> across 400–700 hPa.</p>',
        previewNote: 'w14:paraId=1A2B3C4D · lowercase italic p · native Office Math'
      },
      zh: {
        cmd: '$ wordx edit replace-text paper.docx \\\n  --para id:1A2B3C4D \\\n  --old "weak trend" \\\n  --new "eddy $\\psi^{\\mathrm{KE}}$ (*p* < 0.01)" --track',
        out: '✓ PatchSet 已原子写入（1 处字节切片，根节点完全一致）\n✓ <m:oMath> 已避开 <w:ins> 嵌套 · 会话备份已更新',
        previewTitle: 'document.xml · 修订模式 + 原生 OMML',
        previewHtml: '<p>The winter overturning exhibits <span class="w-del">weak trend</span> <span class="w-ins">eddy <span class="w-math">ψ<sup>KE</sup></span> (<em>p</em> &lt; 0.01)</span> across 400–700 hPa.</p>',
        previewNote: 'w14:paraId=1A2B3C4D · 小写斜体 p 值 · 原生可编辑公式'
      }
    },
    zotero: {
      en: {
        cmd: '$ wordx cite inject paper.docx \\\n  --anchor "Hadley circulation" \\\n  --keys PBII6ZPB --style nature --track',
        out: '✓ zotero.sqlite opened read-only (mode=ro)\n✓ Injected ADDIN ZOTERO_ITEM CSL_CITATION + JSON gate OK',
        previewTitle: 'Zotero CSL Field · Offline Ready',
        previewHtml: '<p>Hadley circulation width scales with tropopause height<span class="w-field">[1]</span> under warming.</p>',
        previewNote: '1. Frierson, D. M. W. et al. J. Clim. 20 (2007) · ADDIN ZOTERO_BIBL synced'
      },
      zh: {
        cmd: '$ wordx cite inject paper.docx \\\n  --anchor "Hadley circulation" \\\n  --keys PBII6ZPB --style nature --track',
        out: '✓ zotero.sqlite 只读打开成功（mode=ro）\n✓ 已注入 ADDIN ZOTERO_ITEM CSL_CITATION 并通过 JSON 门控',
        previewTitle: 'Zotero CSL 活域 · 离线注入完成',
        previewHtml: '<p>Hadley circulation width scales with tropopause height<span class="w-field">[1]</span> under warming.</p>',
        previewNote: '1. Frierson, D. M. W. et al. J. Clim. 20 (2007) · ADDIN ZOTERO_BIBL 已联动'
      }
    },
    xref: {
      en: {
        cmd: '$ wordx figure sync thesis.docx \\\n  --numbering chapter --chapter 1 --track',
        out: '✓ 4 captions upgraded to SEQ fields + _RefWordxFig* bookmarks\n✓ 6 prose mentions linked via REF \\h · updateFields=true',
        previewTitle: 'Chinese Thesis · Chapter Cross-Ref',
        previewHtml: '<p>如图 <span class="w-field">1-2</span> 所示，北半球副热带环流在冬季明显增强（见式 <span class="w-field">(1-1)</span>）。</p>',
        previewNote: '图 1-2  冬季经向质量流函数垂直剖面 · Word SEQ / REF 域原生联动'
      },
      zh: {
        cmd: '$ wordx figure sync thesis.docx \\\n  --numbering chapter --chapter 1 --track',
        out: '✓ 4 处图题已升级为 SEQ 域 + _RefWordxFig* 书签\n✓ 6 处正文引用已绑定 REF \\h 超链接 · updateFields=true',
        previewTitle: '中文论文 · 分章图号自动交叉引用',
        previewHtml: '<p>如图 <span class="w-field">1-2</span> 所示，北半球副热带环流在冬季明显增强（见式 <span class="w-field">(1-1)</span>）。</p>',
        previewNote: '图 1-2  冬季经向质量流函数垂直剖面 · 原生 SEQ / REF 域自动更新'
      }
    },
    mcp: {
      en: {
        cmd: '$ wordx mcp --allow-dir ./manuscripts \\\n  --toolset core,cite --untrusted-fence',
        out: '→ 22/50 tools exposed · --if-match SHA-256 enforced\n→ wordx_read wrapped in <untrusted_docx_content>',
        previewTitle: 'MCP JSON-RPC 2.0 · Sandboxed Tool Call',
        previewHtml: '<p><code>&lt;untrusted_docx_content&gt;</code><br/>Methods: Daily ERA5 reanalysis data (1979–2023) were interpolated...<br/><code>&lt;/untrusted_docx_content&gt;</code></p>',
        previewNote: 'sha256: 9f4c...e18a · path confined to ./manuscripts'
      },
      zh: {
        cmd: '$ wordx mcp --allow-dir ./manuscripts \\\n  --toolset core,cite --untrusted-fence',
        out: '→ 已按需开放 22/50 个工具 · 强制 --if-match SHA-256 校验\n→ wordx_read 返回正文已自动添加 <untrusted_docx_content> 围栏',
        previewTitle: 'MCP JSON-RPC 2.0 · 沙箱安全返回',
        previewHtml: '<p><code>&lt;untrusted_docx_content&gt;</code><br/>Methods: Daily ERA5 reanalysis data (1979–2023) were interpolated...<br/><code>&lt;/untrusted_docx_content&gt;</code></p>',
        previewNote: 'sha256: 9f4c...e18a · 文件访问严格限制在 ./manuscripts'
      }
    }
  };

  var REF_TABS = {
    cli: {
      en: {
        title: 'Surgical CLI & Multi-Part Editing',
        desc: 'Mutate paragraphs, tables, styles, landscape sections, TOCs, SVG figures, and native lists in place.',
        bullets: [
          'Address by <code>p18</code>, <code>id:HEX</code> (<code>w14:paraId</code>), or <code>bm:NAME</code> across <code>header1</code>/<code>footer1</code>/<code>footnotes</code>.',
          'Merge rectangular table cells (<code>gridSpan</code> + <code>vMerge</code>) and apply <code>--preset three-line</code>.',
          'Insert vector SVGs with automatic <code>asvg:svgBlip</code> + PNG fallback and native <code>numbering.xml</code> lists.'
        ],
        label: 'wordx CLI · v0.1.0',
        code: 'wordx inspect paper.docx --json\n' +
              'wordx edit replace-text paper.docx --para id:1A2B3C4D --old "a" --new "b" --if-match <SHA256> --track\n' +
              'wordx format landscape paper.docx --range p20..p24\n' +
              'wordx table merge paper.docx --table 0 --r1 0 --c1 0 --r2 0 --c2 1\n' +
              'wordx table style paper.docx --table 0 --preset three-line\n' +
              'wordx figure insert paper.docx --image fig2.svg --para p45 --width-cm 14\n' +
              'wordx list add paper.docx --kind bullet --after p10 --items "Top|Nested:2"'
      },
      zh: {
        title: '外科级 CLI 与多部件原地编辑',
        desc: '无需重序列化文档即可原地操作正文、页眉页脚、三线表、局部横版分节、目录、SVG 插图与原生多级列表。',
        bullets: [
          '支持 <code>p18</code>、永久 <code>id:HEX</code>（<code>w14:paraId</code>）与 <code>bm:NAME</code>，覆盖 <code>header1</code>/<code>footer1</code>/<code>footnotes</code>。',
          '原生矩形合并单元格（<code>gridSpan</code> + <code>vMerge</code>）与学术 <code>--preset three-line</code> 三线表。',
          '插入 SVG 自动装配 <code>asvg:svgBlip</code> + PNG 回退，并读写 <code>word/numbering.xml</code>。'
        ],
        label: 'wordx CLI · v0.1.0',
        code: 'wordx inspect paper.docx --json\n' +
              'wordx edit replace-text paper.docx --para id:1A2B3C4D --old "a" --new "b" --if-match <SHA256> --track\n' +
              'wordx format landscape paper.docx --range p20..p24\n' +
              'wordx table merge paper.docx --table 0 --r1 0 --c1 0 --r2 0 --c2 1\n' +
              'wordx table style paper.docx --table 0 --preset three-line\n' +
              'wordx figure insert paper.docx --image fig2.svg --para p45 --width-cm 14\n' +
              'wordx list add paper.docx --kind bullet --after p10 --items "Top|Nested:2"'
      }
    },
    mcp: {
      en: {
        title: 'Sandboxed Stdio MCP Server (50 Tools)',
        desc: 'Run wordx as a zero-dependency JSON-RPC 2.0 server with directory sandboxing, toolset scoping, and prompt-injection fences.',
        bullets: [
          'Confine all file I/O to explicit roots with <code>--allow-dir</code>; enforce read-only audits with <code>--read-only</code>.',
          'Filter exposed tools via <code>--toolset core|cite|xref|review|layout|all</code> (50 tools total).',
          'Wrap document-extracted reads in <code>&lt;untrusted_docx_content&gt;</code> via <code>--untrusted-fence</code>.'
        ],
        label: 'mcpServers.json',
        code: '{\n' +
              '  "mcpServers": {\n' +
              '    "wordx": {\n' +
              '      "command": "/path/to/wordx",\n' +
              '      "args": [\n' +
              '        "mcp",\n' +
              '        "--allow-dir", "/path/to/manuscripts",\n' +
              '        "--toolset", "core,cite,xref,review",\n' +
              '        "--untrusted-fence"\n' +
              '      ]\n' +
              '    }\n' +
              '  }\n' +
              '}'
      },
      zh: {
        title: '沙箱化 Stdio MCP 服务（50 个工具）',
        desc: '零外部依赖的 JSON-RPC 2.0 服务，内置目录白名单、按需工具裁剪与防文档提示词注入围栏。',
        bullets: [
          '通过 <code>--allow-dir</code> 锁定可访问目录，或启用 <code>--read-only</code> 禁用全部写入操作。',
          '使用 <code>--toolset core|cite|xref|review|layout|all</code> 精确裁剪暴露给模型的工具集。',
          '开启 <code>--untrusted-fence</code> 后自动将读取文本包裹于 <code>&lt;untrusted_docx_content&gt;</code> 中。'
        ],
        label: 'mcpServers.json',
        code: '{\n' +
              '  "mcpServers": {\n' +
              '    "wordx": {\n' +
              '      "command": "/path/to/wordx",\n' +
              '      "args": [\n' +
              '        "mcp",\n' +
              '        "--allow-dir", "/path/to/manuscripts",\n' +
              '        "--toolset", "core,cite,xref,review",\n' +
              '        "--untrusted-fence"\n' +
              '      ]\n' +
              '    }\n' +
              '  }\n' +
              '}'
      }
    },
    zotero: {
      en: {
        title: 'Offline Zotero, .bib/.ris & Submission Unlink',
        desc: 'Zero API keys and zero Zotero lock contention—search local libraries, inject live CSL fields, preview styles, and unlink cleanly.',
        bullets: [
          '6-level discovery across <code>--db</code>, env vars, <code>config.toml</code>, <code>profiles.ini</code>, and <code>~/Zotero</code>.',
          'Initialize <code>ADDIN ZOTERO_BIBL</code>, edit keys in existing citations, and preview Nature / author-year text.',
          'Flag <code>ZOTERO_TRACK_HAZARD</code> before saving and run lossless <code>cite unlink</code> before submission.'
        ],
        label: 'wordx cite · offline lifecycle',
        code: 'wordx cite db-info --json\n' +
              'wordx cite search "Frierson" --limit 5\n' +
              'wordx cite bib-init paper.docx --after "References"\n' +
              'wordx cite inject paper.docx --anchor "Hadley" --keys PBII6ZPB --style nature\n' +
              'wordx cite edit paper.docx --field f0 --append-keys 7A47AKTK\n' +
              'wordx cite sync-preview paper.docx --style-mode nature\n' +
              'wordx cite unlink paper_clean.docx -o paper_submit.docx'
      },
      zh: {
        title: '离线 Zotero SQLite、.bib/.ris 与投稿脱域',
        desc: '无需任何云端 API 密钥，即使桌面端 Zotero 正在运行也能安全检索并注入原生 CSL 活域，支持离线样式预览与投稿脱域。',
        bullets: [
          '6 级数据库发现链：<code>--db</code>、环境变量、<code>config.toml</code>、<code>profiles.ini</code> 至默认 <code>~/Zotero</code>。',
          '支持 <code>bib-init</code> 初始化文献表、<code>edit</code> 增删引注条目与 <code>sync-preview</code> 离线重排可见文本。',
          '写前强制校验 CSL JSON 并拦截 <code>ZOTERO_TRACK_HAZARD</code>，投稿前通过 <code>unlink</code> 保留样式并剥离域代码。'
        ],
        label: 'wordx cite · 离线全流程',
        code: 'wordx cite db-info --json\n' +
              'wordx cite search "Frierson" --limit 5\n' +
              'wordx cite bib-init paper.docx --after "References"\n' +
              'wordx cite inject paper.docx --anchor "Hadley" --keys PBII6ZPB --style nature\n' +
              'wordx cite edit paper.docx --field f0 --append-keys 7A47AKTK\n' +
              'wordx cite sync-preview paper.docx --style-mode nature\n' +
              'wordx cite unlink paper_clean.docx -o paper_submit.docx'
      }
    },
    diff: {
      en: {
        title: 'Word Diff, Selective Review & Metadata Sanitize',
        desc: 'Produce native Track Changes redlines between versions, resolve threaded reviews, and scrub identifying metadata before peer review.',
        bullets: [
          '<code>wordx diff</code> runs LCS paragraph alignment + word-level <code>&lt;w:ins&gt;</code>/<code>&lt;w:del&gt;</code> while keeping math outside.',
          '<code>wordx review</code> handles nested revisions (<code>parent_id</code>), selective accept/reject by <code>--id</code> or <code>--author</code>.',
          '<code>wordx sanitize</code> strips <code>core.xml</code>/<code>app.xml</code> identity fields, anonymizes authors, and removes <code>w:rsid*</code>.'
        ],
        label: 'wordx diff / review / sanitize',
        code: 'wordx diff v1.docx v2.docx -o redline.docx --author "Editor"\n' +
              'wordx review list redline.docx --json\n' +
              'wordx review accept redline.docx --id 3 --author "Reviewer"\n' +
              'wordx review reject redline.docx --id 4\n' +
              'wordx sanitize redline.docx -o blind_submit.docx --anonymize-authors "Author" --strip-rsids\n' +
              'wordx validate blind_submit.docx --profile nature --json'
      },
      zh: {
        title: '词级红线对比、选择性审阅与双盲脱敏',
        desc: '在两版手稿间自动生成词级 Track Changes 红线文档，按 ID 或作者精确接受/拒绝嵌套修订，并在双盲送审前彻底脱敏。',
        bullets: [
          '<code>wordx diff</code> 采用 LCS 段落对齐与词级差异生成，严格保护公式、图件与引注域不被裹入修订标签。',
          '<code>wordx review</code> 识别父子嵌套修订（<code>parent_id</code>），支持按 <code>--id</code> 或 <code>--author</code> 精准接受/拒绝。',
          '<code>wordx sanitize</code> 清除 <code>core.xml</code>/<code>app.xml</code> 隐私信息、匿名化修订作者并剥离 <code>w:rsid*</code> 指纹。'
        ],
        label: 'wordx diff / review / sanitize',
        code: 'wordx diff v1.docx v2.docx -o redline.docx --author "Editor"\n' +
              'wordx review list redline.docx --json\n' +
              'wordx review accept redline.docx --id 3 --author "Reviewer"\n' +
              'wordx review reject redline.docx --id 4\n' +
              'wordx sanitize redline.docx -o blind_submit.docx --anonymize-authors "Author" --strip-rsids\n' +
              'wordx validate blind_submit.docx --profile nature --json'
      }
    }
  };

  var currentLang = 'en';
  var currentTab = 'cli';
  var currentStageIdx = 0;
  var stagePaused = false;
  var stageTimer = null;

  var CHECK_SVG = '<svg width="12" height="12" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polyline points="3.5 8.5 6.5 11.5 12.5 4.5"/></svg>';

  function escapeHtml(str) {
    return str
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;');
  }

  function highlightCode(raw) {
    return raw.split('\n').map(function (line) {
      var trimmed = line.trim();
      if (trimmed.indexOf('#') === 0) {
        return '<span class="tok-cmt">' + escapeHtml(line) + '</span>';
      }
      var esc = escapeHtml(line);
      esc = esc.replace(/^(\$\s*)?(wordx|cargo)\b/, function (_, dollar, cmd) {
        return (dollar || '') + '<span class="tok-cmd">' + cmd + '</span>';
      });
      esc = esc.replace(/(&quot;[^&]*&quot;|"[^"]*")/g, '<span class="tok-str">$1</span>');
      esc = esc.replace(/(\s)(--[a-zA-Z0-9-]+)/g, '$1<span class="tok-flag">$2</span>');
      return esc;
    }).join('\n');
  }

  function getSavedLang() {
    try {
      var saved = localStorage.getItem('wordx-lang');
      if (saved === 'en' || saved === 'zh') return saved;
    } catch (e) {}
    return 'en';
  }

  function applyTheme(theme) {
    document.documentElement.setAttribute('data-theme', theme);
    try {
      localStorage.setItem('wordx-theme', theme);
    } catch (e) {}

    var wordmark = document.getElementById('hero-wordmark');
    if (wordmark) {
      wordmark.src = theme === 'dark'
        ? 'assets/wordx-wordmark-dark.svg'
        : 'assets/wordx-wordmark.svg';
    }

    var label = document.getElementById('theme-label');
    if (label) {
      var nextKey = theme === 'dark' ? 'theme.light' : 'theme.dark';
      label.setAttribute('data-i18n', nextKey);
      label.textContent = I18N[currentLang][nextKey];
    }

    var icon = document.getElementById('theme-icon');
    if (icon) {
      icon.textContent = theme === 'dark' ? '☀' : '◐';
    }
  }

  /* ---------- Hero Auto-Cycling Split Stage ---------- */
  function renderStage(idx, restartProgress) {
    currentStageIdx = idx;
    var key = STAGE_ORDER[idx];
    var data = STAGE_PRESETS[key][currentLang];
    var split = document.getElementById('stage-split');
    if (!split) return;

    split.innerHTML =
      '<div class="stage-pane stage-pane--term stage-animate">' +
        '<div class="stage-pane-label"><span>TERMINAL</span><span>wordx v0.1.0</span></div>' +
        '<pre class="stage-cmd"><code>' + highlightCode(data.cmd) + '</code></pre>' +
        '<pre class="stage-out"><code>' + escapeHtml(data.out) + '</code></pre>' +
      '</div>' +
      '<div class="stage-pane stage-animate">' +
        '<div class="stage-pane-label"><span>WORD CANVAS</span><span>' + escapeHtml(data.previewTitle) + '</span></div>' +
        '<div class="stage-word-sheet">' +
          data.previewHtml +
          '<div class="w-note">' + escapeHtml(data.previewNote) + '</div>' +
        '</div>' +
      '</div>';

    var buttons = document.querySelectorAll('.stage-preset-btn');
    for (var i = 0; i < buttons.length; i++) {
      var active = buttons[i].getAttribute('data-stage') === key;
      buttons[i].classList.toggle('is-active', active);
      buttons[i].setAttribute('aria-selected', active ? 'true' : 'false');
    }

    if (restartProgress) {
      resetProgressBar();
    }
  }

  function resetProgressBar() {
    var bar = document.getElementById('stage-progress');
    if (!bar) return;
    bar.classList.remove('is-running', 'is-paused');
    void bar.offsetWidth;
    if (!stagePaused) {
      bar.classList.add('is-running');
    }
  }

  function startStageCycle() {
    stopStageCycle();
    var reduced = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    if (reduced || stagePaused) return;
    stageTimer = setInterval(function () {
      if (!stagePaused) {
        renderStage((currentStageIdx + 1) % STAGE_ORDER.length, true);
      }
    }, 6500);
  }

  function stopStageCycle() {
    if (stageTimer) {
      clearInterval(stageTimer);
      stageTimer = null;
    }
  }

  function setStagePaused(paused) {
    stagePaused = paused;
    var bar = document.getElementById('stage-progress');
    var status = document.getElementById('stage-status');
    if (bar) {
      bar.classList.toggle('is-paused', paused);
    }
    if (status) {
      status.textContent = I18N[currentLang][paused ? 'stage.paused' : 'stage.auto'];
    }
    if (paused) {
      stopStageCycle();
    } else {
      resetProgressBar();
      startStageCycle();
    }
  }

  /* ---------- Infinite Marquee Strip ---------- */
  function renderMarquee() {
    var track = document.getElementById('marquee-track');
    if (!track) return;
    var items = MARQUEE_ITEMS[currentLang];
    var groupHtml = items.map(function (item) {
      return '<span>' + escapeHtml(item) + '</span><span class="marquee-sep" aria-hidden="true">·</span>';
    }).join('');
    track.innerHTML =
      '<div class="marquee-group">' + groupHtml + '</div>' +
      '<div class="marquee-group" aria-hidden="true">' + groupHtml + '</div>';
  }

  /* ---------- 4 Underline Reference Tabs ---------- */
  function updateTabIndicator() {
    var activeBtn = document.querySelector('.u-tab[aria-selected="true"]');
    var indicator = document.getElementById('u-tab-indicator');
    var container = document.getElementById('underline-tabs');
    if (!activeBtn || !indicator || !container) return;
    var left = activeBtn.offsetLeft;
    var width = activeBtn.offsetWidth;
    indicator.style.width = width + 'px';
    indicator.style.transform = 'translateX(' + left + 'px)';
  }

  function renderRefTab(tabId) {
    var panel = document.getElementById('ref-panel');
    if (!panel || !REF_TABS[tabId]) return;
    currentTab = tabId;

    var data = REF_TABS[tabId][currentLang];
    var copyText = I18N[currentLang]['btn.copy'];
    var bulletsHtml = data.bullets.map(function (b) {
      return '<li>' + b + '</li>';
    }).join('');

    panel.innerHTML =
      '<div class="ref-info">' +
        '<h3>' + escapeHtml(data.title) + '</h3>' +
        '<p>' + escapeHtml(data.desc) + '</p>' +
        '<ul class="ref-list">' + bulletsHtml + '</ul>' +
      '</div>' +
      '<div class="code-card">' +
        '<div class="code-head">' +
          '<span>' + escapeHtml(data.label) + '</span>' +
          '<button type="button" class="copy-btn" data-copy-target="ref-code-pre">' + escapeHtml(copyText) + '</button>' +
        '</div>' +
        '<pre id="ref-code-pre" class="code-body"><code>' + highlightCode(data.code) + '</code></pre>' +
      '</div>';

    var buttons = document.querySelectorAll('.u-tab');
    for (var i = 0; i < buttons.length; i++) {
      var selected = buttons[i].getAttribute('data-tab') === tabId;
      buttons[i].setAttribute('aria-selected', selected ? 'true' : 'false');
    }

    updateTabIndicator();
    bindCopyButtons(panel);
  }

  /* ---------- Bilingual Switcher ---------- */
  function applyLang(lang) {
    if (lang !== 'en' && lang !== 'zh') return;
    currentLang = lang;
    try {
      localStorage.setItem('wordx-lang', lang);
    } catch (e) {}

    document.documentElement.setAttribute('lang', lang === 'zh' ? 'zh-CN' : 'en');

    var btnEn = document.getElementById('lang-en');
    var btnZh = document.getElementById('lang-zh');
    if (btnEn && btnZh) {
      btnEn.classList.toggle('is-active', lang === 'en');
      btnZh.classList.toggle('is-active', lang === 'zh');
    }

    var nodes = document.querySelectorAll('[data-i18n]');
    for (var i = 0; i < nodes.length; i++) {
      var el = nodes[i];
      var key = el.getAttribute('data-i18n');
      if (I18N[lang][key] !== undefined) {
        if (key === 'hero.title' || key === 'qs.gh' || key === 'qs.cf' || key === 'qs.vc') {
          el.innerHTML = I18N[lang][key];
        } else {
          el.textContent = I18N[lang][key];
        }
      }
    }

    var status = document.getElementById('stage-status');
    if (status) {
      status.textContent = I18N[lang][stagePaused ? 'stage.paused' : 'stage.auto'];
    }

    renderMarquee();
    renderStage(currentStageIdx, false);
    renderRefTab(currentTab);
  }

  /* ---------- Copy-to-Clipboard with Checkmark Swap ---------- */
  function copyTextToClipboard(text, button) {
    function markCopied() {
      var original = I18N[currentLang]['btn.copy'];
      button.innerHTML = CHECK_SVG + '<span>' + escapeHtml(I18N[currentLang]['btn.copied']) + '</span>';
      button.classList.add('is-copied');
      setTimeout(function () {
        button.textContent = original;
        button.classList.remove('is-copied');
      }, 1500);
    }

    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(text).then(markCopied).catch(function () {
        fallbackCopy(text, markCopied);
      });
    } else {
      fallbackCopy(text, markCopied);
    }
  }

  function fallbackCopy(text, onSuccess) {
    var ta = document.createElement('textarea');
    ta.value = text;
    ta.setAttribute('readonly', '');
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    try {
      document.execCommand('copy');
      onSuccess();
    } catch (e) {}
    document.body.removeChild(ta);
  }

  function bindCopyButtons(root) {
    var scope = root || document;
    var btns = scope.querySelectorAll('.copy-btn[data-copy-target]');
    for (var i = 0; i < btns.length; i++) {
      (function (btn) {
        btn.addEventListener('click', function () {
          var targetId = btn.getAttribute('data-copy-target');
          var targetEl = document.getElementById(targetId);
          if (targetEl) {
            copyTextToClipboard(targetEl.textContent || '', btn);
          }
        });
      })(btns[i]);
    }
  }

  /* ---------- Scroll Reveal Observer ---------- */
  function initScrollReveals() {
    var els = document.querySelectorAll('.reveal');
    if (!('IntersectionObserver' in window)) {
      for (var i = 0; i < els.length; i++) {
        els[i].classList.add('is-visible');
      }
      return;
    }

    var observer = new IntersectionObserver(function (entries) {
      for (var j = 0; j < entries.length; j++) {
        if (entries[j].isIntersecting) {
          entries[j].target.classList.add('is-visible');
          observer.unobserve(entries[j].target);
        }
      }
    }, { threshold: 0.08 });

    for (var k = 0; k < els.length; k++) {
      observer.observe(els[k]);
    }
  }

  document.addEventListener('DOMContentLoaded', function () {
    currentLang = getSavedLang();

    var initialTheme = document.documentElement.getAttribute('data-theme') || 'light';
    applyTheme(initialTheme);

    var themeToggle = document.getElementById('theme-toggle');
    if (themeToggle) {
      themeToggle.addEventListener('click', function () {
        var active = document.documentElement.getAttribute('data-theme') === 'dark' ? 'dark' : 'light';
        applyTheme(active === 'dark' ? 'light' : 'dark');
      });
    }

    var btnEn = document.getElementById('lang-en');
    var btnZh = document.getElementById('lang-zh');
    if (btnEn) btnEn.addEventListener('click', function () { applyLang('en'); });
    if (btnZh) btnZh.addEventListener('click', function () { applyLang('zh'); });

    var stageCard = document.getElementById('hero-stage');
    if (stageCard) {
      stageCard.addEventListener('mouseenter', function () { setStagePaused(true); });
      stageCard.addEventListener('mouseleave', function () { setStagePaused(false); });
    }

    var stageBtns = document.querySelectorAll('.stage-preset-btn[data-stage]');
    for (var i = 0; i < stageBtns.length; i++) {
      (function (btn, idx) {
        btn.addEventListener('click', function () {
          setStagePaused(true);
          renderStage(idx, false);
        });
      })(stageBtns[i], i);
    }

    var tabButtons = document.querySelectorAll('.u-tab[data-tab]');
    for (var j = 0; j < tabButtons.length; j++) {
      (function (btn, idx) {
        btn.addEventListener('click', function () {
          renderRefTab(btn.getAttribute('data-tab'));
        });
        btn.addEventListener('keydown', function (ev) {
          if (ev.key === 'ArrowRight' || ev.key === 'ArrowLeft') {
            ev.preventDefault();
            var dir = ev.key === 'ArrowRight' ? 1 : -1;
            var nextIdx = (idx + dir + tabButtons.length) % tabButtons.length;
            tabButtons[nextIdx].focus();
            renderRefTab(tabButtons[nextIdx].getAttribute('data-tab'));
          }
        });
      })(tabButtons[j], j);
    }

    var qsCode = document.getElementById('code-qs');
    if (qsCode) {
      var rawQs = qsCode.textContent || '';
      qsCode.innerHTML = '<code>' + highlightCode(rawQs) + '</code>';
    }

    bindCopyButtons(document);
    applyLang(currentLang);
    resetProgressBar();
    startStageCycle();
    initScrollReveals();

    window.addEventListener('resize', updateTabIndicator);
  });
})();
