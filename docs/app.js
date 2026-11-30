/* ==========================================================================
   wordx v0.4.0 Docs — Theme Toggle, Bilingual EN/中文 Switcher,
   Interactive Capability Tabs & Copy-to-Clipboard
   ========================================================================== */

(function () {
  'use strict';

  var I18N = {
    en: {
      'nav.architecture': 'Architecture',
      'nav.capabilities': 'Capabilities',
      'nav.comparison': 'Comparison',
      'nav.quickstart': 'Quickstart',
      'nav.deploy': 'Deploy',
      'theme.dark': 'Dark',
      'theme.light': 'Light',
      'hero.eyebrow': 'Pure-Rust Surgical OOXML Engine · Built for AI Agents & Academic Manuscripts',
      'hero.title': 'Edit Word manuscripts at byte precision without breaking a single equation or citation.',
      'hero.subtitle': 'wordx patches .docx archives via UTF-8 byte-span slicing instead of full-DOM re-serialization—preserving mc:Ignorable namespaces, native OMML math, Track Changes, and offline Zotero/EndNote fields intact.',
      'badge.rust': 'Pure Rust',
      'badge.deps': 'Zero Runtime Deps',
      'badge.mcp': 'MCP Server (39 Tools)',
      'hero.ctaPrimary': 'Explore Capabilities',
      'hero.ctaArch': '7-Crate Architecture',
      'hero.ctaQuick': 'Quickstart & MCP',
      'hero.ctaCmp': 'Compare Alternatives',
      'arch.kicker': '01 / Architecture',
      'arch.title': 'Surgical Byte-Span Pipeline & Offline Zotero Flow',
      'arch.lead': 'Seven focused Rust crates isolate ZIP passthrough, zero-copy XML span indexing, OMML compilation, citation safety, and OS Word synchronization.',
      'arch.fig1': 'Descending byte-span patches keep <w:document> roots, media streams, and namespaces byte-identical.',
      'arch.fig2': '6-level Zotero discovery opens zotero.sqlite strictly read-only (mode=ro / immutable=1) with pre-write JSON gates.',
      'crate.pkg': 'Zero-recompression raw_copy_file media passthrough, SHA-256 --if-match concurrency guard, single rolling *.backup_session.docx, and atomic replace.',
      'crate.span': 'quick-xml UTF-8 byte indexer across body, headers, footers, footnotes, endnotes, and comments; skips mc:Fallback textboxes; id:<HEX> & bm:<NAME> locators.',
      'crate.omml': 'Bidirectional LaTeX-subset to native ECMA-376 <m:oMath>, <m:f> stacked fractions, <m:d> delimiters, and Nature <m:eqArr> #(n) equations.',
      'crate.cite': 'Zotero, EndNote, Mendeley & NoteExpress field protection, read-only SQLite & .bib/.ris search, ZOTERO_TRACK_HAZARD detection, and lossless unlink.',
      'crate.review': 'LCS word diff, nested Track Changes accept/reject, threaded comments, footnotes, hyperlinks, SVG Blip figures, multi-journal & CN xrefs, tables, lists, TOC & linting.',
      'crate.bridge': 'macOS AppleScript & Windows PowerShell COM live Word sync (--word-sync), real page/line locate, PDF export & DPI PNG rasterization with headless LibreOffice fallback.',
      'crate.cli': 'Unified CLI binary, transactional batch JSON runner, ~/.config/wordx/config.toml support, and sandboxed 39-tool JSON-RPC 2.0 MCP server.',
      'cap.kicker': '02 / Capabilities & CLI',
      'cap.title': 'Everything in wordx v0.4.0, Organized by Workflow',
      'cap.lead': 'Select a domain below to inspect supported XML primitives, safety invariants, and copy-ready CLI commands.',
      'tab.surgical': 'Surgical Edits & Track Changes',
      'tab.zotero': 'Offline Zotero & Citations',
      'tab.xref': 'Multi-Journal & CN Xrefs',
      'tab.omml': 'OMML Math & Linter',
      'tab.layout': 'Layout, Styles, TOC & Tables',
      'tab.figures': 'SVG Figures & Native Lists',
      'tab.review': 'Diff, Sanitize, Notes & Links',
      'tab.mcp': 'Sandboxed MCP & SHA-256',
      'cmp.kicker': '03 / Comparison',
      'cmp.title': 'Why Surgical Byte-Span Beats Full-DOM Rewriters',
      'cmp.lead': 'Architectural comparison across runtime overhead, namespace preservation, academic citations, cross-references, and agent sandboxing.',
      'cmp.colFeature': 'Capability',
      'cmp.row1': 'Runtime & Footprint',
      'cmp.row2': 'Mutation Strategy (mc:Ignorable & Textboxes)',
      'cmp.row3': 'Offline Zotero SQLite & Native CSL Fields',
      'cmp.row4': 'Multi-Journal & Chinese Chapter Xrefs',
      'cmp.row5': 'LaTeX-Subset → Native OMML & Linter',
      'cmp.row6': 'Track Changes, LCS Diff & Sanitize',
      'cmp.row7': 'MCP Sandbox (--allow-dir, --toolset, --untrusted-fence)',
      'cmp.row8': 'Zero-Recompress Media & Rolling Session Backup',
      'cmp.rustBinary': 'Pure Rust binary',
      'cmp.byteSpan': 'Byte-span PatchSet',
      'cmp.domRewrite': 'Full DOM re-serialize',
      'cmp.liveCom': 'Requires live Word',
      'cmp.domWrapper': 'SDK DOM wrapper',
      'cmp.zoteroFull': '6-level RO + ZOTERO_ITEM/BIBL',
      'cmp.none': 'None',
      'cmp.xrefFull': 'Fig/Tab/Eq + SEQ/REF',
      'cmp.manual': 'Manual UI only',
      'cmp.ommlFull': '<m:oMath> + eqArr + lint',
      'cmp.basic': 'Basic insert',
      'cmp.partial': 'Partial',
      'cmp.diffFull': 'LCS diff + selective accept/reject',
      'cmp.mcpFull': '39 tools + SHA-256 --if-match',
      'cmp.na': 'N/A',
      'cmp.unfiltered': 'Unfiltered stdio',
      'cmp.backupFull': 'raw_copy + *.backup_session.docx',
      'cmp.rezip': 'Re-zips all parts',
      'qs.kicker': '04 / Quickstart & MCP',
      'qs.title': 'Build, Inspect, and Wire Into Any MCP Client',
      'qs.lead': 'Zero runtime dependencies. Compile once from source or point Antigravity, Claude Code, or Cursor directly at the binary.',
      'qs.buildTitle': '1. Build & First Surgical Inspection',
      'qs.buildDesc': 'Build the release binary from source (uses macOS RAM-disk script when available to avoid SSD writes) and inspect any manuscript with SHA-256 digest verification.',
      'qs.mcpTitle': '2. Sandboxed MCP Server Config',
      'qs.mcpDesc': 'Confine the 39-tool stdio server to explicit directories with --allow-dir, filter exposed capabilities via --toolset, and fence document reads with --untrusted-fence.',
      'qs.cfgDesc': 'Optional defaults in <code>~/.config/wordx/config.toml</code> (or <code>%APPDATA%\\wordx\\config.toml</code>):',
      'dep.kicker': '05 / Free Static Hosting',
      'dep.title': 'Zero-Build Deployment on GitHub Pages or Cloudflare Pages',
      'dep.lead': 'The entire docs/ directory is pure HTML, CSS, ES5-compatible JS, and validated SVG assets—no Node.js, npm, or bundler required.',
      'dep.ghTitle': 'GitHub Pages (Included Workflow)',
      'dep.ghDesc': 'Automatically deploys whenever docs/ or .github/workflows/pages.yml changes on main.',
      'dep.ghStep1': 'Open repository <strong>Settings → Pages</strong> on GitHub.',
      'dep.ghStep2': 'Under <strong>Build and deployment → Source</strong>, select <strong>GitHub Actions</strong>.',
      'dep.ghStep3': 'Push to <code>main</code> or manually trigger <strong>Deploy GitHub Pages</strong> from the Actions tab.',
      'dep.cfTitle': 'Cloudflare Pages (Instant Edge Mirror)',
      'dep.cfDesc': 'Deploy globally at zero cost with zero build commands.',
      'dep.cfStep1': 'In Cloudflare Dashboard, go to <strong>Workers &amp; Pages → Create → Pages → Connect to Git</strong>.',
      'dep.cfStep2': 'Set <strong>Framework preset</strong> to <code>None</code> and leave <strong>Build command</strong> blank.',
      'dep.cfStep3': 'Set <strong>Build output directory</strong> to <code>docs</code> and click <strong>Save and Deploy</strong>.',
      'footer.copy': 'wordx v0.4.0 · Dual-licensed under MIT OR Apache-2.0 · Pure-Rust Surgical OOXML',
      'footer.top': 'Back to top ↑',
      'btn.copy': 'Copy',
      'btn.copied': 'Copied'
    },
    zh: {
      'nav.architecture': '架构流水线',
      'nav.capabilities': '核心能力',
      'nav.comparison': '方案对比',
      'nav.quickstart': '快速开始',
      'nav.deploy': '免费部署',
      'theme.dark': '暗色',
      'theme.light': '亮色',
      'hero.eyebrow': '纯 Rust 外科手术级 OOXML 引擎 · 专为 AI Agent 与学术手稿打造',
      'hero.title': '以字节级精度修订 Word 手稿，绝不破坏任何公式与文献域代码。',
      'hero.subtitle': 'wordx 通过 UTF-8 字节跨度切片原地修补 .docx 压缩包，彻底避免全量 DOM 重序列化——完整保留 mc:Ignorable 命名空间、原生 OMML 公式、修订模式（Track Changes）以及离线 Zotero / EndNote 引注域。',
      'badge.rust': '纯 Rust 实现',
      'badge.deps': '零运行时依赖',
      'badge.mcp': 'MCP 服务（39 个工具）',
      'hero.ctaPrimary': '探索全部能力',
      'hero.ctaArch': '7-Crate 架构',
      'hero.ctaQuick': '快速开始与 MCP',
      'hero.ctaCmp': '横向对比',
      'arch.kicker': '01 / 系统架构',
      'arch.title': '外科手术级字节切片流水线与离线 Zotero 闭环',
      'arch.lead': '7 个职责清晰的 Rust crate 严格隔离 ZIP 无损透传、零拷贝 XML 字节索引、OMML 公式编译、引注防破坏护栏与跨平台 Word 联动。',
      'arch.fig1': '逆序字节跨度补丁（PatchSet）确保 <w:document> 根节点、媒体流与全部命名空间字节级一致。',
      'arch.fig2': '6 级 Zotero 库发现机制以严格只读模式（mode=ro / immutable=1）读取 zotero.sqlite，并通过写前 JSON 语法门控。',
      'crate.pkg': 'raw_copy_file 媒体零重压缩透传、SHA-256 --if-match 并发校验、单会话唯一滚动备份 *.backup_session.docx 与同盘原子替换。',
      'crate.span': 'quick-xml 零拷贝 UTF-8 字节索引，覆盖正文、页眉页脚、脚注尾注与批注；自动跳过文本框 mc:Fallback；支持 id:<HEX> 与 bm:<NAME> 锚点。',
      'crate.omml': 'LaTeX 子集与原生 ECMA-376 <m:oMath> 双向编译，支持 <m:f> 堆叠分式、<m:d> 自适应括号及 Nature <m:eqArr> 右对齐 #(n) 公式。',
      'crate.cite': '保护 Zotero、EndNote、Mendeley 与 NoteExpress 域代码；只读检索本地 SQLite 与 .bib/.ris；检测 ZOTERO_TRACK_HAZARD 并支持无损 unlink。',
      'crate.review': 'LCS 词级对比红线、父子嵌套修订选择性接受/拒绝、Threaded 批注、脚注尾注、超链接、SVG Blip 图件、多期刊及中文章节交叉引用与审校 lint。',
      'crate.bridge': 'macOS AppleScript 与 Windows PowerShell COM 实时联动（--word-sync）、物理页码/行号定位、PDF 导出及 DPI 光栅化（带 LibreOffice 无头回退）。',
      'crate.cli': '统一 CLI 二进制、事务级 batch JSON 批量执行、~/.config/wordx/config.toml 配置读取，以及沙箱化 39 工具 JSON-RPC 2.0 MCP 服务。',
      'cap.kicker': '02 / 核心能力与 CLI',
      'cap.title': 'wordx v0.4.0 全量能力工作流总览',
      'cap.lead': '切换下方标签页，查看各领域的底层 OOXML 保障机制与可直接复制执行的 CLI 命令。',
      'tab.surgical': '外科修订与嵌套 Track Changes',
      'tab.zotero': '离线 Zotero 与多库引注',
      'tab.xref': '多期刊与中文章节交叉引用',
      'tab.omml': 'OMML 原生公式与审稿 Linter',
      'tab.layout': '分节横版、中西文样式与三线表',
      'tab.figures': 'SVG 双态插图与原生列表',
      'tab.review': '文档对比、脱敏、批注与超链接',
      'tab.mcp': '沙箱 MCP 与 SHA-256 并发锁',
      'cmp.kicker': '03 / 方案对比',
      'cmp.title': '为何外科字节切片全面胜出全量 DOM 重写',
      'cmp.lead': '从运行时依赖、命名空间保真、学术引注、交叉引用到 Agent 沙箱隔离的架构级对比。',
      'cmp.colFeature': '核心维度',
      'cmp.row1': '运行时与分发体积',
      'cmp.row2': 'XML 修改机制（mc:Ignorable 与文本框）',
      'cmp.row3': '离线 Zotero SQLite 与原生 CSL 域代码',
      'cmp.row4': '多期刊与中文分章交叉引用（SEQ/REF）',
      'cmp.row5': 'LaTeX 子集 → 原生 OMML 与学术 Linter',
      'cmp.row6': '修订模式、LCS 红线对比与隐私脱敏',
      'cmp.row7': 'MCP 沙箱（--allow-dir / --toolset / --untrusted-fence）',
      'cmp.row8': '媒体零重压缩与滚动会话备份',
      'cmp.rustBinary': '纯 Rust 单二进制',
      'cmp.byteSpan': '字节跨度 PatchSet',
      'cmp.domRewrite': '全量 DOM 重序列化',
      'cmp.liveCom': '强依赖桌面 Word 进程',
      'cmp.domWrapper': 'SDK DOM 封装层',
      'cmp.zoteroFull': '6 级只读发现 + ZOTERO_ITEM/BIBL',
      'cmp.none': '不支持',
      'cmp.xrefFull': '图/表/公式 + 原生 SEQ/REF',
      'cmp.manual': '仅限界面手动点选',
      'cmp.ommlFull': '<m:oMath> + eqArr + lint',
      'cmp.basic': '基础文本插入',
      'cmp.partial': '部分支持',
      'cmp.diffFull': 'LCS 对比 + 按 ID/作者接受拒绝',
      'cmp.mcpFull': '39 工具 + SHA-256 --if-match',
      'cmp.na': '不适用',
      'cmp.unfiltered': '无过滤 stdio',
      'cmp.backupFull': 'raw_copy + *.backup_session.docx',
      'cmp.rezip': '全包重压缩',
      'qs.kicker': '04 / 快速开始与 MCP 接入',
      'qs.title': '源码编译、首次体检与 MCP 客户端配置',
      'qs.lead': '零外部运行时依赖。源码编译单二进制后，即可直接在 Antigravity、Claude Code 或 Cursor 中配置接入。',
      'qs.buildTitle': '1. 编译构建与首次并发安全修订',
      'qs.buildDesc': '从源码编译 Release 二进制，并通过 inspect 获取 SHA-256 摘要，以乐观并发锁安全执行带 Track Changes 与 OMML 公式的文本替换。',
      'qs.mcpTitle': '2. 沙箱化 MCP 服务配置',
      'qs.mcpDesc': '通过 --allow-dir 将 39 个 MCP 工具严格限制在指定目录内，使用 --toolset 按需裁剪工具组，并启用 --untrusted-fence 防范文档提示词注入。',
      'qs.cfgDesc': '可选全局默认配置 <code>~/.config/wordx/config.toml</code>（Windows 为 <code>%APPDATA%\\wordx\\config.toml</code>）：',
      'dep.kicker': '05 / 零成本静态部署',
      'dep.title': '零构建部署至 GitHub Pages 或 Cloudflare Pages',
      'dep.lead': '整个 docs/ 目录仅包含原生 HTML、CSS、零依赖 JS 与 vectorcraft-cli 校验的 SVG 资产，无需 Node.js、npm 或打包器。',
      'dep.ghTitle': 'GitHub Pages（已内置工作流）',
      'dep.ghDesc': '每当 main 分支的 docs/ 或 .github/workflows/pages.yml 更新时自动触发部署。',
      'dep.ghStep1': '在 GitHub 仓库打开 <strong>Settings → Pages</strong>。',
      'dep.ghStep2': '在 <strong>Build and deployment → Source</strong> 中选择 <strong>GitHub Actions</strong>。',
      'dep.ghStep3': '推送代码至 <code>main</code> 分支，或在 Actions 页面手动触发 <strong>Deploy GitHub Pages</strong>。',
      'dep.cfTitle': 'Cloudflare Pages（全球边缘加速）',
      'dep.cfDesc': '零构建命令、零费用全球 CDN 分发。',
      'dep.cfStep1': '进入 Cloudflare 控制台 <strong>Workers &amp; Pages → Create → Pages → Connect to Git</strong>。',
      'dep.cfStep2': '将 <strong>Framework preset</strong> 设为 <code>None</code>，<strong>Build command</strong> 留空。',
      'dep.cfStep3': '将 <strong>Build output directory</strong> 设为 <code>docs</code>，点击 <strong>Save and Deploy</strong> 即可上线。',
      'footer.copy': 'wordx v0.4.0 · MIT / Apache-2.0 双协议开源 · 纯 Rust 外科手术级 OOXML 引擎',
      'footer.top': '返回顶部 ↑',
      'btn.copy': '复制',
      'btn.copied': '已复制'
    }
  };

  var TABS = {
    surgical: {
      en: {
        title: 'Surgical Edits, Nested Track Changes & Textboxes',
        desc: 'Mutate paragraphs in document body, headers, footers, footnotes, and endnotes using stable paragraph IDs or bookmarks—never corrupting <mc:AlternateContent> textboxes or wrapping math/citations inside revision tags.',
        bullets: [
          'Locators: <code>p18</code> index, stable <code>id:1A2B3C4D</code> (<code>w14:paraId</code>), <code>bm:MethodIntro</code> bookmark, or <code>--anchor</code> substring.',
          'Textbox safety: skips <code>&lt;mc:Fallback&gt;</code> duplicates inside <code>&lt;mc:AlternateContent&gt;</code> so VML mirrors never drift.',
          'Nested Track Changes: safely emits <code>&lt;w:ins&gt;</code> / <code>&lt;w:del&gt;</code> with inherited run fonts and sizes, keeping <code>&lt;m:oMath&gt;</code> and <code>fldChar</code> outside.',
          'Multi-part edits: target <code>--part header1|footer1|footnotes|endnotes</code> directly with automatic style inheritance.'
        ],
        codeLabel: 'wordx edit · surgical & track changes',
        code: 'wordx inspect paper.docx --json\n' +
              'wordx search paper.docx "Hadley" --part document\n\n' +
              '# Stable w14:paraId anchor + inline OMML & italic p-value\n' +
              'wordx edit replace-text paper.docx \\\n' +
              '  --para id:1A2B3C4D \\\n' +
              '  --old "weakening trend" \\\n' +
              '  --new "eddy \\$u\'v\'\\$ (*p* < 0.01)" \\\n' +
              '  --track\n\n' +
              '# Mutate header1 without touching body or media\n' +
              'wordx edit replace-text paper.docx \\\n' +
              '  --part header1 --para p0 \\\n' +
              '  --old "Draft" --new "Revised Manuscript"'
      },
      zh: {
        title: '外科级文本修订、嵌套 Track Changes 与文本框防重',
        desc: '通过稳定段落 ID（w14:paraId）、书签或锚点文本直接修订正文、页眉、页脚、脚注与尾注；自动跳过 <mc:AlternateContent> 内的 VML 回退副本，且绝不将公式与引注域裹入修订标签。',
        bullets: [
          '多维定位：支持段落索引 <code>p18</code>、永久 ID <code>id:1A2B3C4D</code>（<code>w14:paraId</code>）、书签 <code>bm:NAME</code> 与 <code>--anchor</code> 文本锚定。',
          '文本框免疫：自动跳过 <code>&lt;mc:Fallback&gt;</code> 重复分支，彻底消除文本框双倍索引错乱。',
          '安全修订标记：<code>--track</code> 自动继承邻近字体字号生成 <code>&lt;w:ins&gt;</code> / <code>&lt;w:del&gt;</code>，严格保护 <code>&lt;m:oMath&gt;</code> 与 <code>fldChar</code>。',
          '多部件操作：通过 <code>--part header1|footer1|footnotes|endnotes</code> 精确读写页眉页脚与注释。'
        ],
        codeLabel: 'wordx edit · 稳定锚点与修订模式',
        code: 'wordx inspect paper.docx --json\n' +
              'wordx search paper.docx "Hadley" --part document\n\n' +
              '# 基于 w14:paraId 锚点替换并生成原生公式与小写斜体 p 值\n' +
              'wordx edit replace-text paper.docx \\\n' +
              '  --para id:1A2B3C4D \\\n' +
              '  --old "weakening trend" \\\n' +
              '  --new "eddy \\$u\'v\'\\$ (*p* < 0.01)" \\\n' +
              '  --track\n\n' +
              '# 直接修改页眉 header1，正文与图片流零触碰\n' +
              'wordx edit replace-text paper.docx \\\n' +
              '  --part header1 --para p0 \\\n' +
              '  --old "Draft" --new "Revised Manuscript"'
      }
    },
    zotero: {
      en: {
        title: 'Offline Zotero SQLite, .bib/.ris & Citation Guard',
        desc: 'Search local Zotero databases strictly read-only while Zotero Desktop is running, inject live ADDIN ZOTERO_ITEM CSL_CITATION and ADDIN ZOTERO_BIBL fields, edit multi-key citations, preview formatted text, and unlink cleanly for submission.',
        bullets: [
          '6-level DB discovery: <code>--db</code> → <code>WORDX_ZOTERO_DB</code> → <code>ZOTERO_DATA_DIR</code> → <code>config.toml</code> → <code>profiles.ini</code> + <code>prefs.js</code> → <code>~/Zotero</code>.',
          'Read-only WAL safe: opens <code>zotero.sqlite</code> via <code>mode=ro</code> (falling back to <code>immutable=1</code>) plus local <code>.bib</code> / <code>.ris</code> libraries.',
          'Full lifecycle: <code>bib-init</code>, <code>inject</code> (live / placeholder / EndNote CWYW), <code>edit</code> (<code>--append-keys</code> / <code>--remove-keys</code>), <code>sync-preview</code>, and lossless <code>unlink</code>.',
          'Hazard gates: validates every CSL JSON payload pre-write and flags <code>ZOTERO_TRACK_HAZARD</code> if citations sit inside <code>&lt;w:ins&gt;</code>/<code>&lt;w:del&gt;</code>.'
        ],
        codeLabel: 'wordx cite · offline Zotero workflow',
        code: 'wordx cite db-info --json\n' +
              'wordx cite search "Frierson" --limit 5\n' +
              'wordx cite search "Hadley" --bib refs.ris --json\n\n' +
              '# Initialize ADDIN ZOTERO_BIBL & inject live CSL citation\n' +
              'wordx cite bib-init paper.docx --after "References"\n' +
              'wordx cite inject paper.docx --anchor "Hadley circulation" \\\n' +
              '  --keys ABCD1234 --style nature --track\n\n' +
              '# Mutate citation keys, preview text & unlink for submission\n' +
              'wordx cite edit paper.docx --field f0 --append-keys NEWKEY1 --remove-keys OLDKEY\n' +
              'wordx cite sync-preview paper.docx --style-mode nature\n' +
              'wordx cite unlink paper_clean.docx -o paper_submit.docx'
      },
      zh: {
        title: '离线 Zotero SQLite、.bib/.ris 与全流程引注引擎',
        desc: '在 Zotero 桌面端运行期间以严格只读模式检索本地数据库，原生注入 ADDIN ZOTERO_ITEM CSL_CITATION 与 ADDIN ZOTERO_BIBL 域代码，支持增删多篇文献、离线预览刷新与投稿前无损 unlink。',
        bullets: [
          '6 级库路径自动发现：<code>--db</code> → <code>WORDX_ZOTERO_DB</code> → <code>ZOTERO_DATA_DIR</code> → <code>config.toml</code> → <code>profiles.ini</code>+<code>prefs.js</code> → <code>~/Zotero</code>。',
          'WAL 零锁读取：通过 <code>mode=ro</code>（回退 <code>immutable=1</code>）只读访问 <code>zotero.sqlite</code>，并原生支持 <code>.bib</code> / <code>.ris</code> 与 EndNote CWYW。',
          '全周期命令：<code>bib-init</code> 初始化文献表、<code>inject</code> 注入、<code>edit</code>（<code>--append-keys</code> / <code>--remove-keys</code>）、<code>sync-preview</code> 预览与 <code>unlink</code>。',
          '写前门控：每次写盘强制校验全部 CSL JSON 语法与 <code>\\\\super</code> 转义，并检测 <code>ZOTERO_TRACK_HAZARD</code> 修订嵌套风险。'
        ],
        codeLabel: 'wordx cite · 离线 Zotero 与投稿脱域',
        code: 'wordx cite db-info --json\n' +
              'wordx cite search "Frierson" --limit 5\n' +
              'wordx cite search "Hadley" --bib refs.ris --json\n\n' +
              '# 初始化 ADDIN ZOTERO_BIBL 并注入原生 CSL 活域引注\n' +
              'wordx cite bib-init paper.docx --after "References"\n' +
              'wordx cite inject paper.docx --anchor "Hadley circulation" \\\n' +
              '  --keys ABCD1234 --style nature --track\n\n' +
              '# 增删引注条目、离线预览文本、投稿前无损 unlink\n' +
              'wordx cite edit paper.docx --field f0 --append-keys NEWKEY1 --remove-keys OLDKEY\n' +
              'wordx cite sync-preview paper.docx --style-mode nature\n' +
              'wordx cite unlink paper_clean.docx -o paper_submit.docx'
      }
    },
    xref: {
      en: {
        title: 'Multi-Journal & Chinese Chapter-Numbered Xrefs',
        desc: 'Zotero-style automatic numbering, reordering, and hyperlink binding across Figures, Tables, and Equations—supporting Nature Extended Data, Supplementary Materials, custom prefixes, and Chinese chapter-numbered theses.',
        bullets: [
          'English & Journal scopes: <code>Fig. 1</code>, <code>Fig. 1a</code> (splits subpanel outside REF), <code>Fig. S1</code>, <code>Extended Data Table 1</code>, <code>Eq. (2)</code>, <code>--label Scheme</code>.',
          'Chinese thesis & chapter numbering: <code>图1-2</code>, <code>表2-1</code>, <code>式(1-2)</code>, <code>公式（2-2）</code>, <code>附图1</code> with <code>--numbering auto|flat|chapter</code> and <code>--chapter 1</code>.',
          'Native Word fields: upgrades captions to <code>SEQ</code> fields + <code>_RefWordx*</code> bookmarks and prose mentions to clickable <code>REF \\h</code> fields, enabling <code>&lt;w:updateFields w:val="true"/&gt;</code>.',
          'Dangling detection: flags broken references, compound ranges (<code>Figs. 2–5</code>), and lists safely.'
        ],
        codeLabel: 'wordx figure / table / eq / xref',
        code: '# Unified sync across figures, tables & equations\n' +
              'wordx xref list paper.docx --json\n' +
              'wordx xref sync paper.docx\n\n' +
              '# Reorder & delete figures/tables with Track Changes\n' +
              'wordx figure reorder paper.docx --delete 4 --order 1,7,2,3,5,6 --track\n' +
              'wordx figure sync supp.docx --scope supplementary --label Scheme --track\n' +
              'wordx table sync paper.docx --scope extended_data --track\n' +
              'wordx eq sync paper.docx --track\n\n' +
              '# Chinese chapter-numbered thesis & native REF \\h linking\n' +
              'wordx figure sync thesis.docx --numbering chapter --chapter 2\n' +
              'wordx figure link paper.docx --scope main\n' +
              'wordx table link paper.docx --scope main\n' +
              'wordx eq link paper.docx'
      },
      zh: {
        title: '多期刊体例与中文分章编号（图/表/公式）交叉引用',
        desc: '提供类 Zotero 的全自动图、表、公式编号同步、删插重排与超链接绑定，完整覆盖 Nature 扩展数据/补充材料、自定义前缀（Scheme）及中文硕博论文分章编号体系。',
        bullets: [
          '英文期刊与子图智能切分：支持 <code>Fig. 1</code>、<code>Fig. 1a</code>（仅将主号升级为 REF，子图字母 <code>a</code> 保留在域外）、<code>Fig. S1</code>、<code>Extended Data Table 1</code>、<code>Eq. (2)</code> 与 <code>--label Scheme</code>。',
          '中文分章编号：原生解析与同步 <code>图1-2</code>、<code>表2-1</code>、<code>式(1-2)</code>、<code>公式（2-2）</code>、<code>附图1</code>，支持 <code>--numbering auto|flat|chapter</code> 与 <code>--chapter N</code>。',
          'Word 原生域联动：自动将题注升级为 <code>SEQ</code> 域与 <code>_RefWordx*</code> 书签，将正文引用升级为可点击 <code>REF \\h</code> 域并开启 <code>updateFields</code>。',
          '悬空检测：精准识别断链引用并安全跳过复合区间（如 <code>Figs. 2–5</code>）。'
        ],
        codeLabel: 'wordx figure / table / eq / xref',
        code: '# 图、表、公式全量检查与同步\n' +
              'wordx xref list paper.docx --json\n' +
              'wordx xref sync paper.docx\n\n' +
              '# 删图重排并保留 Track Changes\n' +
              'wordx figure reorder paper.docx --delete 4 --order 1,7,2,3,5,6 --track\n' +
              'wordx figure sync supp.docx --scope supplementary --label Scheme --track\n' +
              'wordx table sync paper.docx --scope extended_data --track\n' +
              'wordx eq sync paper.docx --track\n\n' +
              '# 中文论文分章编号与原生 REF \\h 域链接\n' +
              'wordx figure sync thesis.docx --numbering chapter --chapter 2\n' +
              'wordx figure link paper.docx --scope main\n' +
              'wordx table link paper.docx --scope main\n' +
              'wordx eq link paper.docx'
      }
    },
    omml: {
      en: {
        title: 'Native OMML Math Compiler & Academic/Nature Linter',
        desc: 'Compile inline and display LaTeX-subset expressions into interactive Word <m:oMath> and <m:oMathPara> structures, while auditing manuscripts for typographic and structural hazards.',
        bullets: [
          'Interactive Office Math: builds <code>&lt;m:f&gt;</code> stacked fractions, <code>&lt;m:d&gt;</code> adaptive delimiters, <code>&lt;m:sSup&gt;</code>/<code>&lt;m:sSub&gt;</code>, and Nature <code>&lt;m:eqArr&gt;</code> right-aligned <code>#(n)</code> display equations.',
          'Anti-degradation: rejects slash-degraded fractions inside math and isolates superscript Unicode minus (<code>−</code>) fonts cleanly.',
          'Academic & Nature lint profiles: enforces hyphen (<code>-</code>), en-dash (<code>–</code>), and minus sign (<code>−</code>) rules, bans prose em-dashes (<code>—</code>), and verifies lowercase italic <em>p</em>-values.',
          'Structural diagnostics: checks <code>xml:space="preserve"</code> run boundaries, orphan math nodes, and <code>styles.xml</code> <code>FONT_PLATFORM_DRIFT</code>.'
        ],
        codeLabel: 'wordx omml & academic/nature lint',
        code: '# Insert inline OMML variables & italic p-values safely\n' +
              'wordx edit insert-after paper.docx --para p14 \\\n' +
              '  --text "The streamfunction \$\\psi^{\\\\mathrm{KE}}\$ correlates strongly (\$r = 0.84\$, *p* < 0.01)."\n\n' +
              '# Display equation with right-aligned #(1) Nature tag\n' +
              'wordx edit insert-after paper.docx --para p15 \\\n' +
              '  --text "\$\$\\\\frac{\\\\partial \\\\psi}{\\\\partial p} = -\\\\frac{R}{f_0} \\\\nabla^2 T #(1)\$\$"\n\n' +
              '# Run strict Nature manuscript audit & structural validation\n' +
              'wordx validate paper.docx --profile nature --json'
      },
      zh: {
        title: '原生 OMML 交互公式编译与 Academic / Nature 审稿 Linter',
        desc: '将行内与行间 LaTeX 子集直接编译为可点击编辑的 Word 原生 <m:oMath> / <m:oMathPara> 结构，并针对学术出版规范执行全量静态体检。',
        bullets: [
          '原生交互公式：生成 <code>&lt;m:f&gt;</code> 堆叠分式、<code>&lt;m:d&gt;</code> 自适应括号、上下标树及 Nature 右对齐 <code>#(n)</code> 编号的 <code>&lt;m:eqArr&gt;</code> 阵列公式。',
          '防降级校验：自动拦截斜杠降级分式，隔离上标负号（<code>−</code>）字体属性，确保零乱码。',
          '学术排版规则：检查连字符 <code>-</code> / 短破折号 <code>–</code> / 负号 <code>−</code> 三剑客规范、禁止正文长破折号 <code>—</code>，核验小写斜体 <em>p</em> 值。',
          '底层隐患扫描：检测跨 Run 边界缺失 <code>xml:space="preserve"</code>、孤儿公式节点及 <code>styles.xml</code> 跨平台字体漂移（<code>FONT_PLATFORM_DRIFT</code>）。'
        ],
        codeLabel: 'wordx omml 与学术规范验证',
        code: '# 插入带原生 OMML 公式与小写斜体 p 值的文本\n' +
              'wordx edit insert-after paper.docx --para p14 \\\n' +
              '  --text "The streamfunction \$\\psi^{\\\\mathrm{KE}}\$ correlates strongly (\$r = 0.84\$, *p* < 0.01)."\n\n' +
              '# 插入 Nature 风格右对齐编号 #(1) 行间公式\n' +
              'wordx edit insert-after paper.docx --para p15 \\\n' +
              '  --text "\$\$\\\\frac{\\\\partial \\\\psi}{\\\\partial p} = -\\\\frac{R}{f_0} \\\\nabla^2 T #(1)\$\$"\n\n' +
              '# 运行 Nature 级别手稿全量体检\n' +
              'wordx validate paper.docx --profile nature --json'
      }
    },
    layout: {
      en: {
        title: 'Multi-Section Landscape Layout, CN/EN Styles, TOC & Three-Line Tables',
        desc: 'Control typography, Chinese/English font pairing, section breaks, landscape sub-ranges, page numbering restarts, TOC/TOF/LOT fields, and full surgical table cell merging and three-line styling.',
        bullets: [
          'Typography & styles: inspect/set <code>styles.xml</code> definitions, CN/EN font pairing (<code>"Times New Roman"</code> + <code>"宋体"</code> + <code>"小四"</code>), clear direct formatting, or apply presets (<code>nature-cover-letter</code>).',
          'Multi-section geometry: insert section/page breaks, convert arbitrary paragraph ranges to <code>landscape</code>, restart section page numbers (<code>--restart 1 --title-pg true</code>), and insert TOC/LOT/LOF.',
          'Surgical tables: <code>list</code>, <code>read</code>, <code>set-cell</code>, <code>insert-row</code>, <code>delete-row</code>, <code>merge</code> (rectangular <code>gridSpan</code>+<code>vMerge</code>), <code>split</code>, <code>widths --percent</code>, and <code>--preset three-line</code>.',
          'Interactive checkboxes: toggle Unicode or native <code>&lt;w14:checkbox&gt;</code> SDTs by label.'
        ],
        codeLabel: 'wordx format & table · layout, styles & three-line',
        code: '# CN/EN typography + section landscape + page numbering + TOC\n' +
              'wordx format text paper.docx --all --font "Times New Roman" --east-asia "宋体" --size "小四"\n' +
              'wordx format landscape paper.docx --range p20..p24\n' +
              'wordx format page-num paper.docx --section 1 --format decimal --restart 1 --title-pg true\n' +
              'wordx format toc paper.docx --kind toc --after p1 --title "Contents"\n\n' +
              '# Surgical table merge, column widths, three-line preset & checkbox\n' +
              'wordx table merge paper.docx --table 0 --r1 0 --c1 0 --r2 0 --c2 1\n' +
              'wordx table widths paper.docx --table 0 --widths 2500,4500 --percent\n' +
              'wordx table style paper.docx --table 0 --preset three-line\n' +
              'wordx table checkbox form.docx --label "Online Purchase" --checked true'
      },
      zh: {
        title: '多节横版页面、中西文字体样式、目录与三线表工程',
        desc: '精细调控中西文混排字体与字号、分节符与局部横向页面、分节页码重置、目录/图表索引（TOC/LOF/LOT）生成，以及表格矩形合并、列宽比例与学术三线表样式。',
        bullets: [
          '样式与字体：读写 <code>styles.xml</code> 样式定义，一键配对西文与东亚字体（如 <code>"Times New Roman"</code> + <code>"宋体"</code> + <code>"小四"</code>），清理硬编码格式或应用期刊预设。',
          '分节与横版：自动插入分节符将指定段落区间设为 <code>landscape</code> 横版宽表页，支持分节页码重启与首页不同（<code>--title-pg true</code>），一键插入 TOC/LOT/LOF。',
          '表格手术：完整支持 <code>insert-row</code>/<code>delete-row</code>、矩形合并 <code>merge</code>（<code>gridSpan</code>+<code>vMerge</code>）、拆分 <code>split</code>、百分比列宽及学术 <code>--preset three-line</code> 三线表。',
          '表单复选框：按标签切换 Unicode 或原生 <code>&lt;w14:checkbox&gt;</code> 内容控件状态。'
        ],
        codeLabel: 'wordx format & table · 排版、样式与三线表',
        code: '# 中西文字体配对 + 局部横版分节 + 页码重启 + 目录生成\n' +
              'wordx format text paper.docx --all --font "Times New Roman" --east-asia "宋体" --size "小四"\n' +
              'wordx format landscape paper.docx --range p20..p24\n' +
              'wordx format page-num paper.docx --section 1 --format decimal --restart 1 --title-pg true\n' +
              'wordx format toc paper.docx --kind toc --after p1 --title "Contents"\n\n' +
              '# 单元格合并、百分比列宽、学术三线表与复选框切换\n' +
              'wordx table merge paper.docx --table 0 --r1 0 --c1 0 --r2 0 --c2 1\n' +
              'wordx table widths paper.docx --table 0 --widths 2500,4500 --percent\n' +
              'wordx table style paper.docx --table 0 --preset three-line\n' +
              'wordx table checkbox form.docx --label "Online Purchase" --checked true'
      }
    },
    figures: {
      en: {
        title: 'SVG + PNG Blip Figures & Native numbering.xml Lists',
        desc: 'Insert and swap high-DPI raster images or crisp vector SVGs (wiring both asvg:svgBlip and fallback PNG) with collision-free DrawingML IDs, plus native multi-level bullet and decimal lists.',
        bullets: [
          'Native header parsing: reads PNG, JPEG, and SVG dimensions directly with zero external image libraries.',
          'SVG + PNG dual blip: automatically wires <code>asvg:svgBlip</code> alongside a fallback raster, updates <code>[Content_Types].xml</code>, <code>document.xml.rels</code>, and <code>word/media/</code>.',
          'Collision-free <code>&lt;wp:docPr&gt;</code>: scans <code>document.xml</code> plus all headers and footers before allocating DrawingML IDs.',
          'Native <code>word/numbering.xml</code> lists: inspect list definitions (<code>list ls</code>) and insert multi-level bullet/decimal lists via <code>--items "Top|Nested:2"</code>.'
        ],
        codeLabel: 'wordx figure & list · DrawingML & numbering.xml',
        code: '# Inspect & swap figures without recompressing existing media\n' +
              'wordx figure list paper.docx --json\n' +
              'wordx figure replace paper.docx --figure 0 --image fig1_v2.png\n\n' +
              '# Insert SVG (auto-wires asvg:svgBlip + PNG fallback) or high-DPI PNG\n' +
              'wordx figure insert paper.docx --image schematic.svg --para p45 --width-cm 14 \\\n' +
              '  --caption "Figure 2 | Meridional overturning circulation."\n\n' +
              '# Inspect & insert native multi-level lists\n' +
              'wordx list ls paper.docx --json\n' +
              'wordx list add paper.docx --kind bullet --after p10 \\\n' +
              '  --items "Primary finding|Sub-point A:2|Sub-point B:2"'
      },
      zh: {
        title: 'SVG+PNG 双态插图注入与原生 numbering.xml 多级列表',
        desc: '零外部图像库原生解析 PNG/JPEG/SVG 尺寸，安全注入 DrawingML 插图（为 SVG 自动装配 asvg:svgBlip 与回退位图）并生成原生多级项目符号与编号列表。',
        bullets: [
          '原生图像解码：直接解析 PNG、JPEG 与 SVG 物理尺寸与纵横比，无任何第三方图像处理依赖。',
          'SVG 双态装配：同时写入 <code>asvg:svgBlip</code> 矢量扩展与回退位图，自动补全 <code>[Content_Types].xml</code>、<code>.rels</code> 与 <code>word/media/</code>。',
          'ID 零冲突分配：全局扫描正文及全部页眉页脚，确保 <code>&lt;wp:docPr&gt;</code> 编号唯一。',
          '原生多级列表：通过 <code>wordx list ls|add</code> 读写 <code>word/numbering.xml</code>，支持 <code>--items "一级|二级:2"</code> 层级语法。'
        ],
        codeLabel: 'wordx figure & list · 插图与原生列表',
        code: '# 查看已有插图并无损替换图片文件\n' +
              'wordx figure list paper.docx --json\n' +
              'wordx figure replace paper.docx --figure 0 --image fig1_v2.png\n\n' +
              '# 插入矢量 SVG（自动绑定 asvg:svgBlip + PNG 回退）并附带题注\n' +
              'wordx figure insert paper.docx --image schematic.svg --para p45 --width-cm 14 \\\n' +
              '  --caption "Figure 2 | Meridional overturning circulation."\n\n' +
              '# 查看并插入原生 multi-level 项目符号列表\n' +
              'wordx list ls paper.docx --json\n' +
              'wordx list add paper.docx --kind bullet --after p10 \\\n' +
              '  --items "Primary finding|Sub-point A:2|Sub-point B:2"'
      }
    },
    review: {
      en: {
        title: 'LCS Diff, Sanitize, Threaded Comments, Footnotes & Links',
        desc: 'Generate word-level Track Changes redlines between two manuscripts, selectively accept or reject revisions, scrub identifying metadata before peer review, and manage threaded comments, footnotes, hyperlinks, and atomic batches.',
        bullets: [
          '<code>wordx diff</code>: pure-Rust LCS paragraph alignment + word-level <code>&lt;w:ins&gt;</code>/<code>&lt;w:del&gt;</code> redline while keeping math, drawings & citations outside.',
          '<code>wordx review</code>: list revisions (including threaded <code>parentId</code>), accept/reject by <code>--id</code> or <code>--author</code>, or clean all with orphan math checks.',
          '<code>wordx sanitize</code>: inspect or strip <code>core.xml</code>/<code>app.xml</code> metadata, anonymize authors, and strip <code>w:rsid*</code> attributes.',
          'Comments, Footnotes, Links & Batch: range-anchored threaded comments (<code>commentsExtended.xml</code>/<code>commentsIds.xml</code>), footnotes/endnotes CRUD, external hyperlinks, and single-tx <code>wordx batch</code>.'
        ],
        codeLabel: 'wordx diff / review / sanitize / comments / footnote / link',
        code: '# Generate word-level Track Changes redline between v1 and v2\n' +
              'wordx diff v1.docx v2.docx -o redline.docx --author "Editor"\n\n' +
              '# Selectively accept/reject revisions or strip identifying metadata\n' +
              'wordx review list paper.docx --json\n' +
              'wordx review accept paper.docx --id 3 --author "Reviewer"\n' +
              'wordx sanitize paper.docx -o submit.docx --anonymize-authors "Author" --strip-rsids\n\n' +
              '# Threaded comments, footnotes, hyperlinks & atomic batch\n' +
              'wordx comments add paper.docx --para p12 --target-text "Hadley" --text "Clarify DJF."\n' +
              'wordx comments resolve paper.docx --id 1\n' +
              'wordx footnote add paper.docx --para p5 --after "dataset" --text "See Methods."\n' +
              'wordx link add paper.docx --para p10 --target-text "repository" --url "https://example.org/data"\n' +
              'wordx batch paper.docx --script ops.json -o paper_out.docx'
      },
      zh: {
        title: 'LCS 红线对比、双盲脱敏、Threaded 批注、脚注与超链接',
        desc: '在两份手稿间自动生成词级 Track Changes 修订对比，按 ID 或作者选择性接受/拒绝修订，送审前一键清除隐私元数据，并完整支持批注线程、脚注尾注、外部超链接与事务级批处理。',
        bullets: [
          '<code>wordx diff</code>：纯 Rust LCS 段落对齐与词级 <code>&lt;w:ins&gt;</code>/<code>&lt;w:del&gt;</code> 生成，严格将公式、图件与引注域留在修订标记之外。',
          '<code>wordx review</code>：列出全部修订（含 <code>parentId</code> 线程），按 <code>--id</code> 或 <code>--author</code> 精准接受/拒绝，或全量清理并拦截孤儿公式。',
          '<code>wordx sanitize</code>：清理 <code>core.xml</code>/<code>app.xml</code> 隐私信息、匿名化修订/批注作者，并剥离 <code>w:rsid*</code> 编辑指纹。',
          '批注、脚注、链接与批处理：自动注册 <code>commentsExtended.xml</code>/<code>commentsIds.xml</code> 实现可解决批注线程，支持脚注尾注 CRUD、超链接与单事务 <code>batch</code>。'
        ],
        codeLabel: 'wordx diff / review / sanitize / comments / footnote / link',
        code: '# 在两版手稿之间生成词级 Track Changes 修订对比\n' +
              'wordx diff v1.docx v2.docx -o redline.docx --author "Editor"\n\n' +
              '# 按 ID/作者选择性接受或拒绝修订，双盲送审前彻底脱敏\n' +
              'wordx review list paper.docx --json\n' +
              'wordx review accept paper.docx --id 3 --author "Reviewer"\n' +
              'wordx sanitize paper.docx -o submit.docx --anonymize-authors "Author" --strip-rsids\n\n' +
              '# Threaded 批注、脚注、外部超链接与单事务批处理\n' +
              'wordx comments add paper.docx --para p12 --target-text "Hadley" --text "Clarify DJF."\n' +
              'wordx comments resolve paper.docx --id 1\n' +
              'wordx footnote add paper.docx --para p5 --after "dataset" --text "See Methods."\n' +
              'wordx link add paper.docx --para p10 --target-text "repository" --url "https://example.org/data"\n' +
              'wordx batch paper.docx --script ops.json -o paper_out.docx'
      }
    },
    mcp: {
      en: {
        title: 'Sandboxed MCP Server, --untrusted-fence & SHA-256 Concurrency',
        desc: 'Expose 39 structured OOXML tools over stdio JSON-RPC 2.0 with directory sandboxing, toolset scoping, prompt-injection fencing, optimistic SHA-256 locking, and live Word page/line synchronization.',
        bullets: [
          'Directory & read-only sandbox: <code>--allow-dir</code> confines every file path strictly inside approved roots; <code>--read-only</code> disables all mutating tools.',
          'Least-privilege toolsets: <code>--toolset core|cite|xref|review|layout|all</code> narrows the MCP tool surface per agent role.',
          'Prompt-injection defense: <code>--untrusted-fence</code> wraps document-extracted text inside <code>&lt;untrusted_docx_content&gt;</code> fences.',
          'Concurrency & Live Word Bridge: <code>--if-match &lt;SHA256&gt;</code> prevents stale overwrites; <code>--word-sync</code>, <code>wordx locate</code>, and <code>wordx export pdf|pages</code> coordinate safely with Word.'
        ],
        codeLabel: 'wordx mcp · sandboxed server, locate & export',
        code: '# Launch scoped MCP server with prompt-injection fencing\n' +
              'wordx mcp \\\n' +
              '  --allow-dir ./manuscripts \\\n' +
              '  --toolset core,cite,xref \\\n' +
              '  --untrusted-fence\n\n' +
              '# Read-only audit server\n' +
              'wordx mcp --allow-dir ./manuscripts --read-only\n\n' +
              '# Optimistic concurrency, live Word page/line locate & visual export\n' +
              'wordx edit replace-text paper.docx --para p18 --old "a" --new "b" --if-match <SHA256>\n' +
              'wordx locate paper.docx --para p18 --json\n' +
              'wordx export pdf paper.docx -o paper.pdf\n' +
              'wordx export pages paper.docx --out-dir ./pages --dpi 150'
      },
      zh: {
        title: '沙箱化 MCP 服务、提示词注入隔离与 SHA-256 并发锁',
        desc: '零外部依赖的 stdio JSON-RPC 2.0 MCP 服务提供 39 个高内聚工具，内置目录白名单沙箱、工具组按需裁剪、不可信内容围栏、SHA-256 乐观锁以及 Word 实时页码/行号联动。',
        bullets: [
          '路径与只读沙箱：<code>--allow-dir</code> 将所有读写严格限制在授权根目录内；<code>--read-only</code> 一键禁用全部写入工具。',
          '最小权限工具集：支持 <code>--toolset core|cite|xref|review|layout|all</code> 精细裁剪暴露给 Agent 的工具面。',
          '防提示词注入围栏：启用 <code>--untrusted-fence</code> 后，所有从文档读取的正文将自动包裹在 <code>&lt;untrusted_docx_content&gt;</code> 边界标签内。',
          '乐观锁与可视化闭环：<code>--if-match &lt;SHA256&gt;</code> 防止多人/多代理覆盖冲突；配合 <code>wordx locate</code> 与 <code>export pdf|pages</code> 实现页行精准定位与渲染验收。'
        ],
        codeLabel: 'wordx mcp · 沙箱服务、页行定位与导出',
        code: '# 启动受限目录、指定工具组且带防注入围栏的 MCP 服务\n' +
              'wordx mcp \\\n' +
              '  --allow-dir ./manuscripts \\\n' +
              '  --toolset core,cite,xref \\\n' +
              '  --untrusted-fence\n\n' +
              '# 纯只读审计模式\n' +
              'wordx mcp --allow-dir ./manuscripts --read-only\n\n' +
              '# SHA-256 乐观并发写、Word 真实页行查询与 PDF/PNG 导出\n' +
              'wordx edit replace-text paper.docx --para p18 --old "a" --new "b" --if-match <SHA256>\n' +
              'wordx locate paper.docx --para p18 --json\n' +
              'wordx export pdf paper.docx -o paper.pdf\n' +
              'wordx export pages paper.docx --out-dir ./pages --dpi 150'
      }
    }
  };

  var currentLang = 'en';
  var currentTab = 'surgical';

  function getSavedLang() {
    try {
      var saved = localStorage.getItem('wordx-lang');
      if (saved === 'en' || saved === 'zh') return saved;
    } catch (e) {}
    return 'en';
  }

  function applyTheme(theme) {
    var html = document.documentElement;
    html.setAttribute('data-theme', theme);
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

  function escapeHtml(str) {
    return str
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;');
  }

  function renderTab(tabId) {
    var panel = document.getElementById('tab-panel');
    if (!panel || !TABS[tabId]) return;
    currentTab = tabId;

    var data = TABS[tabId][currentLang];
    var copyText = I18N[currentLang]['btn.copy'];

    var bulletsHtml = data.bullets.map(function (b) {
      return '<li>' + b + '</li>';
    }).join('');

    panel.innerHTML =
      '<div class="tab-info">' +
        '<h3>' + escapeHtml(data.title) + '</h3>' +
        '<p>' + escapeHtml(data.desc) + '</p>' +
        '<ul class="tab-bullets">' + bulletsHtml + '</ul>' +
      '</div>' +
      '<div class="code-card">' +
        '<div class="code-head">' +
          '<span>' + escapeHtml(data.codeLabel) + '</span>' +
          '<button type="button" class="copy-btn" data-copy-target="tab-code-pre">' + escapeHtml(copyText) + '</button>' +
        '</div>' +
        '<pre id="tab-code-pre" class="code-body"><code>' + escapeHtml(data.code) + '</code></pre>' +
      '</div>';

    var buttons = document.querySelectorAll('.tab-btn');
    for (var i = 0; i < buttons.length; i++) {
      var btn = buttons[i];
      var selected = btn.getAttribute('data-tab') === tabId;
      btn.setAttribute('aria-selected', selected ? 'true' : 'false');
    }

    bindCopyButtons(panel);
  }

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
        if (key.indexOf('dep.ghStep') === 0 || key.indexOf('dep.cfStep') === 0 || key === 'qs.cfgDesc') {
          el.innerHTML = I18N[lang][key];
        } else {
          el.textContent = I18N[lang][key];
        }
      }
    }

    renderTab(currentTab);
  }

  function copyTextToClipboard(text, button) {
    function markCopied() {
      var original = I18N[currentLang]['btn.copy'];
      button.textContent = I18N[currentLang]['btn.copied'];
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

    var tabButtons = document.querySelectorAll('.tab-btn[data-tab]');
    for (var i = 0; i < tabButtons.length; i++) {
      (function (btn, idx) {
        btn.addEventListener('click', function () {
          renderTab(btn.getAttribute('data-tab'));
        });
        btn.addEventListener('keydown', function (ev) {
          if (ev.key === 'ArrowRight' || ev.key === 'ArrowLeft') {
            ev.preventDefault();
            var dir = ev.key === 'ArrowRight' ? 1 : -1;
            var nextIdx = (idx + dir + tabButtons.length) % tabButtons.length;
            var nextBtn = tabButtons[nextIdx];
            nextBtn.focus();
            renderTab(nextBtn.getAttribute('data-tab'));
          }
        });
      })(tabButtons[i], i);
    }

    bindCopyButtons(document);
    applyLang(currentLang);
  });
})();
