/* ==========================================================================
   WordX v0.2.0 Docs — Theme Switcher, Bilingual EN/中文,
   4-Preset Interactive Split Live Stage, Marquee, Code Explorer &
   Interactive Right-Hand Vertical Scroll Ruler
   MIT OR Apache-2.0
   ========================================================================== */

(function () {
  'use strict';

  var SECTIONS = [
    { id: 'wordx', en: 'WORDX', zh: 'WORDX' },
    { id: 'highlights', en: 'HIGHLIGHTS', zh: '核心特性' },
    { id: 'architecture', en: 'ARCHITECTURE', zh: '架构流水线' },
    { id: 'reference', en: 'REFERENCE', zh: '参考命令' },
    { id: 'benchmarks', en: 'BENCHMARKS', zh: '性能基准' },
    { id: 'quickstart', en: 'QUICKSTART', zh: '快速开始' }
  ];

  var I18N = {
    en: {
      'page.title': 'WordX v0.2.0 — Pure-Rust Surgical OOXML Engine',
      'nav.skip': 'Skip to main content',
      'nav.menuOpen': 'Open section navigation',
      'nav.menuClose': 'Close section navigation',
      'nav.wordx': 'WORDX',
      'nav.highlights': 'HIGHLIGHTS',
      'nav.architecture': 'ARCHITECTURE',
      'nav.reference': 'REFERENCE',
      'nav.benchmarks': 'BENCHMARKS',
      'nav.quickstart': 'QUICKSTART',
      'eye.wordx': '01 / WORDX',
      'eye.wordxMeta': 'PURE RUST · OOXML BYTE-SPAN · V0.2.0',
      'hero.title': 'Edit Word at <em class="accent">byte</em> precision.',
      'hero.sub': 'Surgical UTF-8 byte-span patching for .docx manuscripts—preserving native Cambria Math OMML, Track Changes, and offline Zotero fields intact.',
      'hero.ctaInstall': 'npm install -g wordx',
      'hero.ctaDocs': 'CLI &amp; MCP REFERENCE ↘',
      'hero.meta': 'MIT OR APACHE-2.0 · MACOS · LINUX · WINDOWS · 50 MCP TOOLS',
      'stage.p1': 'Track Changes &amp; Math',
      'stage.p2': 'Offline Zotero',
      'stage.p3': 'Chinese Xref',
      'stage.p4': 'MCP Sandbox',
      'stage.auto': 'AUTO-CYCLING · HOVER TO PAUSE',
      'stage.paused': 'PAUSED',
      'eye.highlights': '02 / HIGHLIGHTS',
      'eye.highlightsMeta': 'ZERO DOM REWRITE · ZERO RUNTIME DEPS',
      'hl.title': 'Six primitives, <span class="accent">zero DOM drift.</span>',
      'hl.lead': 'Built to edit complex academic manuscripts safely without opening Word or re-serializing XML trees.',
      'hl.c1Title': 'OOXML Byte-Span Surgery',
      'hl.c1Desc': 'Hardened across all 7 pure-Rust crates (<code>pkg</code>, <code>span</code>, <code>omml</code>, <code>cite</code>, <code>review</code>, <code>bridge</code>, <code>cli</code>); supports <code>wordx read --part all</code> and <code>search --part all</code> multi-story slicing with depth-aware revision barriers.',
      'hl.c2Title': 'Native OMML Math &amp; TOC',
      'hl.c2Desc': 'Compiles inline and display LaTeX into editable Word <code>&lt;m:oMath&gt;</code> fractions, n-ary brackets, and <code>#(n)</code> equations with <code>Cambria Math</code> validation, plus <code>format toc-styles --levels</code> hardening.',
      'hl.c3Title': 'Offline Zotero &amp; Bilingual CJK Audit',
      'hl.c3Desc': 'Reads <code>zotero.sqlite</code> read-only with hardened BibTeX/RIS &amp; CSL parsers, audits URI drift (<code>--check-db-uri-drift</code>), syncs via <code>cite sync-itemdata</code>, and supports GB/T 7714 <code>--author-case title</code> &amp; <code>--keep-next-bilingual</code>.',
      'hl.c4Title': 'Bilingual Thesis Cross-Refs',
      'hl.c4Desc': 'Auto-numbers Figures, Tables, and Equations across Nature Extended Data and Chinese chapter-numbered theses via native <code>SEQ</code>/<code>REF \\h</code> fields, split-field reassembly, and quiet-open cached sync.',
      'hl.c5Title': 'Split-Root 50-Tool MCP Server',
      'hl.c5Desc': 'Exposes 50 stdio JSON-RPC 2.0 tools with split <code>--allow-read-dir</code> / <code>--allow-write-dir</code> roots, session <code>--author</code>, <code>--toolset</code> scoping, <code>--read-only</code> audits, and <code>--untrusted-fence</code> isolation.',
      'hl.c6Title': 'Validation, Hygiene &amp; Terminal Safety',
      'hl.c6Desc': '<code>wordx validate</code> checks structural OOXML invariants, ZIP case collisions, media magic bytes, and OLE2 <code>EncryptedPackage</code>; escapes C0/C1 &amp; Unicode Bidi output, adds global <code>--no-backup</code>, and repairs <code>FONT_MOJIBAKE</code>.',
      'eye.architecture': '03 / ARCHITECTURE',
      'eye.architectureMeta': '7-CRATE WORKSPACE · PRE-WRITE GATES',
      'arch.title': 'How bytes flow <span class="accent">untouched.</span>',
      'arch.lead': 'Hardened across pkg, span, omml, cite, review, bridge, and cli/mcp—every mutation passes root, schema, ZIP, and citation JSON gates before atomic replacement.',
      'arch.plateWhy': 'FIG 01 · WHY WORDX — BYTE-SPAN SURGERY VS FULL-DOM REWRITERS',
      'arch.platePipe': 'FIG 02 · BYTE-SPAN PIPELINE — PASSTHROUGH ZIP · PATCHSET · ATOMIC COMMIT',
      'arch.plateZotero': 'FIG 03 · OFFLINE ZOTERO FLOW — 6-LEVEL READ-ONLY SQLITE · LIVE CSL FIELDS',
      'eye.reference': '04 / REFERENCE',
      'eye.referenceMeta': 'CLI · MCP · ZOTERO · FORMAT FIX',
      'ref.title': 'Four workflows, <span class="accent">one binary.</span>',
      'ref.lead': 'Copy-ready v0.2.0 commands across multi-story reading, split-root MCP sandboxing, bilingual Zotero sync, and structural validation/format hygiene.',
      'ref.codeRegion': 'Reference workflow command example',
      'tab.cli': 'CLI &amp; --part all',
      'tab.mcp': 'MCP Sandbox',
      'tab.zotero': 'Zotero &amp; CJK Bilingual',
      'tab.redline': 'Validate &amp; Format Fix',
      'btn.copy': 'COPY',
      'btn.copied': 'COPIED',
      'eye.benchmarks': '05 / BENCHMARKS',
      'eye.benchmarksMeta': '−54.0% OUTPUT TOKENS · 61/61 CHECKS',
      'bench.title': '2.18× fewer tokens. <span class="accent">Zero dialogs.</span>',
      'bench.lead': 'Controlled 4-task bilingual manuscript benchmark comparing legacy OpenXML workflows against pure-Rust byte-span surgery.',
      'bench.videoCap': 'DEMO · 1080P WORKFLOW WALKTHROUGH — TRACK CHANGES · OMML · WORD OPEN',
      'bench.adOff': 'AUDIO DESCRIPTION: OFF',
      'bench.adOn': 'AUDIO DESCRIPTION: ON',
      'bench.adReady': 'Audio description enabled. Play video to hear synchronized visual narration.',
      'bench.transcriptToggle': 'VIDEO TRANSCRIPT (00:00 – 00:26)',
      'bench.tr1': '<strong>Act 1 — Kinetic WordX Reveal:</strong> Displays the WordX emblem and headline &ldquo;Pure-Rust Surgical .docx CLI &amp; Sandboxed MCP&rdquo; with core specs: 8.8 MB Binary, 5.5–7.9 ms, 50 MCP Tools, and Zero DOM Re-Serialization.',
      'bench.tr2': '<strong>Act 2 — Workflow Contrast:</strong> Compares a legacy Python/OpenXML manual patching script (71,975 output tokens) against a single <code>wordx edit replace-text</code> command with <code>--track</code> (applied in 23.7 ms, byte-identical root, 33,086 output tokens, &minus;54.0%).',
      'bench.tr3': '<strong>Act 3 — Surgical Redline &amp; Invariants:</strong> Shows bilingual EN/ZH word-level tracked edits in <code>word/document.xml</code> keeping inline Cambria Math OMML (<code>α<sub>k</sub> = 0.94</code>) and Zotero <code>[1]</code> outside revision tags, alongside three passing guard cards: Zotero CSL JSON 100% Valid, Comment #1 Anchors Preserved, and macOS Word 0 Dialogs.',
      'bench.tr4': '<strong>Act 4 — Controlled Benchmark Dashboard (<code>d87f81f</code>):</strong> Animates 4-task bilingual metrics: Output Tokens 71,975 vs 33,086 (&minus;54.0%, 2.18&times;), Fresh Input Tokens 306,117 vs 272,686 (&minus;10.9%), Total Wall-Clock 441.0 s vs 408.0 s (&minus;7.5%), and 61/61 checks with 100% clean macOS Word open.',
      'bench.tr5': '<strong>Act 5 — MCP Outro:</strong> Closes with the WordX emblem, <code>wordx mcp --toolset core,review,cite --untrusted-fence</code>, and repository URL <code>github.com/QianyeSu/WordX</code> (Pure Rust · Zero Runtime Deps · MIT / Apache-2.0).',
      'bench.s1Label': 'OUTPUT TOKENS',
      'bench.s1Sub': '71,975 → 33,086 (2.18× fewer)',
      'bench.s2Label': 'FRESH INPUT TOKENS',
      'bench.s2Sub': '306,117 → 272,686 uncached',
      'bench.s3Label': 'TOTAL WALL-CLOCK',
      'bench.s3Sub': '441.0 s → 408.0 s across 4 tasks',
      'bench.s4Label': 'CHECKS &amp; WORD OPEN',
      'bench.s4Sub': '5 / 5 macOS Word clean (0 dialogs)',
      'bench.note': 'CONTROLLED 4-TASK BILINGUAL BENCHMARK (D87F81F · GEMINI-4-HYDROGEN-HIGH) · CACHE-WEIGHTED INPUT: 472.7K VS 467.6K (−1.1%)',
      'cmp.caption': 'WordX v0.2.0 capability comparison',
      'cmp.colFeature': 'Capability',
      'cmp.r1': 'Runtime',
      'cmp.r1w': 'Pure Rust',
      'cmp.r2': 'XML Mutation',
      'cmp.r2w': 'Byte-span',
      'cmp.r3': 'Offline Zotero SQLite &amp; URI Sync',
      'cmp.r4': 'Bilingual Xrefs, OMML &amp; Mojibake Fix',
      'cmp.r5': 'Sandboxed MCP (50 Tools) &amp; SHA-256',
      'cmp.dom': 'DOM rewrite',
      'cmp.live': 'Live COM',
      'cmp.sdk': 'SDK wrapper',
      'cmp.partial': 'Partial',
      'cmp.unfiltered': 'Unfiltered',
      'cmp.liveOnly': 'Live only',
      'eye.quickstart': '06 / QUICKSTART',
      'eye.quickstartMeta': 'NPM · HOMEBREW · CARGO · MCP',
      'qs.title': 'Install in seconds. <span class="accent">Run anywhere.</span>',
      'qs.lead': 'Prebuilt single-file binaries for macOS, Linux, and Windows, plus a sandboxed stdio MCP server.',
      'qs.pkgHead': 'INSTALL CLI',
      'qs.tabNpm': 'NPM',
      'qs.tabHomebrew': 'HOMEBREW',
      'qs.tabCargo': 'CARGO',
      'qs.installRegion': 'CLI install command',
      'qs.verifyLabel': 'VERIFY INSTALL',
      'qs.mcpHead': 'SANDBOXED MCP SERVER',
      'qs.mcpLabel': 'STDIO SERVER · SCOPED ROOTS',
      'qs.docsBtn': 'FULL README ↗',
      'qs.repoBtn': 'GITHUB REPO ↗',
      'qs.archBtn': 'ARCHITECTURE ↗',
      'qs.skillBtn': 'AGENT SKILL ↗',
      'foot.copy': 'WORDX V0.2.0 · MIT OR APACHE-2.0 · PURE-RUST OOXML',
      'foot.docs': 'REFERENCE',
      'foot.arch': 'ARCHITECTURE',
      'foot.skill': 'SKILL',
      'foot.issues': 'ISSUES',
      'foot.top': 'TOP ↑',
      'alt.heroEmblem': 'WordX cobalt emblem',
      'alt.whyWordx': 'Why WordX: Surgical by design, Streaming and lean, Academic-grade fidelity, Agent-ready MCP',
      'alt.archPipeline': '4-stage surgical OOXML byte-span pipeline',
      'alt.zoteroFlow': '4-stage offline Zotero SQLite to Word field flow',
      'a11y.brandHome': 'WordX home',
      'a11y.langSwitcher': 'Language switcher',
      'a11y.primaryNav': 'Primary navigation',
      'a11y.heroStage': 'Interactive live manuscript preview',
      'a11y.stagePresets': 'Hero preview presets',
      'a11y.codeTabs': 'Reference workflow examples',
      'a11y.installTabs': 'Package manager',
      'a11y.scrollControls': 'Page scroll controls',
      'a11y.sectionShortcuts': 'Section shortcuts',
      'a11y.scrollRuler': 'Page scroll ruler',
      'a11y.themeToggle': 'Toggle color theme',
      'a11y.copyCode': 'Copy reference workflow commands',
      'a11y.copyInstall': 'Copy npm install command',
      'a11y.copyInstallNpm': 'Copy npm install command',
      'a11y.copyInstallHomebrew': 'Copy Homebrew install command',
      'a11y.copyInstallCargo': 'Copy Cargo install command',
      'a11y.copyVerify': 'Copy verify install command',
      'a11y.copyMcp': 'Copy sandboxed MCP server command',
      'a11y.copied': 'Copied to clipboard.',
      'a11y.copiedCode': 'Reference workflow commands copied to clipboard.',
      'a11y.copiedInstall': 'npm install command copied to clipboard.',
      'a11y.copiedInstallNpm': 'npm install command copied to clipboard.',
      'a11y.copiedInstallHomebrew': 'Homebrew install command copied to clipboard.',
      'a11y.copiedInstallCargo': 'Cargo install command copied to clipboard.',
      'a11y.copiedVerify': 'Verify install command copied to clipboard.',
      'a11y.copiedMcp': 'Sandboxed MCP server command copied to clipboard.',
      'a11y.themeDark': 'Dark color theme enabled.',
      'a11y.themeLight': 'Light color theme enabled.',
      'a11y.langEn': 'Language switched to English.',
      'a11y.langZh': 'Language switched to Chinese.',
      'a11y.stagePaused': 'Live preview auto-cycling paused.',
      'a11y.stageResumed': 'Live preview auto-cycling resumed.'
    },
    zh: {
      'page.title': 'WordX v0.2.0 — 纯 Rust 外科手术级 OOXML 引擎',
      'nav.skip': '跳到主要内容',
      'nav.menuOpen': '展开章节导航',
      'nav.menuClose': '收起章节导航',
      'nav.wordx': 'WORDX',
      'nav.highlights': '核心特性',
      'nav.architecture': '架构流水线',
      'nav.reference': '参考命令',
      'nav.benchmarks': '性能基准',
      'nav.quickstart': '快速开始',
      'eye.wordx': '01 / WORDX',
      'eye.wordxMeta': '纯 RUST 内核 · OOXML 字节切片 · V0.2.0',
      'hero.title': '以<em class="accent">字节级</em>精度，手术式编辑 Word。',
      'hero.sub': '基于 UTF-8 字节跨度切片原地修订 .docx 手稿——原生 Cambria Math OMML 公式、Track Changes 修订与离线 Zotero 域分毫不损。',
      'hero.ctaInstall': 'npm install -g wordx',
      'hero.ctaDocs': 'CLI 与 MCP 参考 ↘',
      'hero.meta': 'MIT OR APACHE-2.0 · MACOS · LINUX · WINDOWS · 50 个 MCP 工具',
      'stage.p1': '修订与公式',
      'stage.p2': '离线 Zotero',
      'stage.p3': '中文交叉引用',
      'stage.p4': 'MCP 沙箱',
      'stage.auto': '自动轮播 · 悬停暂停',
      'stage.paused': '已暂停',
      'eye.highlights': '02 / 核心特性',
      'eye.highlightsMeta': '零 DOM 重写 · 零运行时依赖',
      'hl.title': '六大原生能力，<span class="accent">零 DOM 漂移。</span>',
      'hl.lead': '专为高复杂度学术手稿打造，无需打开桌面 Word 或重序列化整棵 XML 树。',
      'hl.c1Title': 'OOXML 字节切片手术',
      'hl.c1Desc': '全 7 个纯 Rust crate（<code>pkg</code>、<code>span</code>、<code>omml</code>、<code>cite</code>、<code>review</code>、<code>bridge</code>、<code>cli</code>）深度加固；支持 <code>wordx read --part all</code> 与 <code>search --part all</code> 跨故事统一精读及修订/文本框隔离屏障。',
      'hl.c2Title': '原生 OMML 公式与目录',
      'hl.c2Desc': '将行内与行间 LaTeX 编译为可编辑 <code>&lt;m:oMath&gt;</code> 分式、大型算符括号与 <code>#(n)</code> 公式并原生识别 <code>Cambria Math</code>，新增 <code>format toc-styles --levels</code> 目录分级样式加固。',
      'hl.c3Title': '离线 Zotero 与双语 CJK 审计同步',
      'hl.c3Desc': '只读读取 <code>zotero.sqlite</code> 并加固 BibTeX/RIS 与 CSL 解析器，支持 <code>--check-db-uri-drift</code> 漂移检测、<code>cite sync-itemdata</code> 同步、GB/T 7714 <code>--author-case title</code> 与 <code>--keep-next-bilingual</code>。',
      'hl.c4Title': '中英双语论文交叉引用',
      'hl.c4Desc': '基于原生 <code>SEQ</code> / <code>REF \\h</code> 书签域与跨段域重组，统一同步 Nature 扩展数据与中文分章编号（图 1-2、表 2-1、式 (1-1)），默认静默缓存更新。',
      'hl.c5Title': '双根沙箱 50 工具 MCP 服务',
      'hl.c5Desc': '通过 stdio JSON-RPC 2.0 暴露 50 个工具，支持读写分离的 <code>--allow-read-dir</code> / <code>--allow-write-dir</code>、会话级 <code>--author</code>、<code>--toolset</code> 裁剪、<code>--read-only</code> 与 <code>--untrusted-fence</code> 隔离。',
      'hl.c6Title': '结构校验、防呆与终端安全',
      'hl.c6Desc': '<code>wordx validate</code> 新增 OOXML 结构不变量、ZIP 大小写冲突、媒体魔数与 OLE2 <code>EncryptedPackage</code> 检测；支持 C0/C1 与 Unicode Bidi 终端转义、全局 <code>--no-backup</code> 及 <code>FONT_MOJIBAKE</code> 修复。',
      'eye.architecture': '03 / 架构流水线',
      'eye.architectureMeta': '7-CRATE 工作区 · 写前三重门控',
      'arch.title': '字节如何在无损门控中<span class="accent">流转。</span>',
      'arch.lead': '全面加固 pkg、span、omml、cite、review、bridge 与 cli/mcp 七大 crate——每次修改均通过根节点、Schema、ZIP 与引注 JSON 门控后再原子替换落盘。',
      'arch.plateWhy': 'FIG 01 · WHY WORDX — 字节切片手术对比全量 DOM 重写',
      'arch.platePipe': 'FIG 02 · 字节切片流水线 — ZIP 透传 · PATCHSET · 原子提交',
      'arch.plateZotero': 'FIG 03 · 离线 ZOTERO 流程 — 6 级只读 SQLITE · 原生 CSL 活域',
      'eye.reference': '04 / 参考命令',
      'eye.referenceMeta': 'CLI · MCP · ZOTERO · 格式修复',
      'ref.title': '四套工作流，<span class="accent">单一二进制。</span>',
      'ref.lead': '覆盖 v0.2.0 多故事精读、双根 MCP 沙箱、双语 Zotero 同步与结构校验/格式修复的可直接复制命令。',
      'ref.codeRegion': '参考工作流命令示例',
      'tab.cli': 'CLI 与 --part all',
      'tab.mcp': 'MCP 双根沙箱',
      'tab.zotero': 'Zotero 与中英双语',
      'tab.redline': '校验、红线与格式修复',
      'btn.copy': '复制',
      'btn.copied': '已复制',
      'eye.benchmarks': '05 / 性能基准',
      'eye.benchmarksMeta': '输出 TOKEN 减少 54.0% · 61/61 校验通过',
      'bench.title': '输出减少 2.18 倍，<span class="accent">零弹窗打开。</span>',
      'bench.lead': '受控 4 项中英双语手稿基准测试：对比传统 OpenXML 脚本与纯 Rust 字节切片手术引擎。',
      'bench.videoCap': 'DEMO · 1080P 全流程演示 — TRACK CHANGES · OMML · WORD 实测打开',
      'bench.adOff': '音频描述：关',
      'bench.adOn': '音频描述：开',
      'bench.adReady': '已开启音频描述。播放视频即可收听同步画面解说。',
      'bench.transcriptToggle': '视频文字稿（00:00 – 00:26）',
      'bench.tr1': '<strong>第一幕 — WordX 动态揭示：</strong>展示 WordX 徽标与主标题“Pure-Rust Surgical .docx CLI &amp; Sandboxed MCP”，以及核心指标：8.8 MB 单文件二进制、5.5–7.9 ms 延迟、50 个 MCP 工具、零 DOM 重序列化。',
      'bench.tr2': '<strong>第二幕 — 工作流对比：</strong>对比传统 Python/OpenXML 手动修补脚本（71,975 输出 Token）与单条 <code>wordx edit replace-text --track</code> 命令（23.7 ms 完成、根节点字节一致、33,086 输出 Token、减少 54.0%）。',
      'bench.tr3': '<strong>第三幕 — 词级红线与结构守护：</strong>展示 <code>word/document.xml</code> 中的中英双语词级修订，保持行内 Cambria Math OMML（<code>α<sub>k</sub> = 0.94</code>）与 Zotero <code>[1]</code> 位于修订标签之外，并验证三项守护：Zotero CSL JSON 100% 合法、批注 #1 锚点保留、macOS Word 零弹窗打开。',
      'bench.tr4': '<strong>第四幕 — 受控基准测试面板（<code>d87f81f</code>）：</strong>动态展示 4 项双语任务指标：输出 Token 71,975 vs 33,086（&minus;54.0%，2.18&times;）、未缓存输入 Token 306,117 vs 272,686（&minus;10.9%）、总耗时 441.0 s vs 408.0 s（&minus;7.5%），以及 61/61 项校验与 macOS Word 100% 干净打开。',
      'bench.tr5': '<strong>第五幕 — MCP 结尾：</strong>以 WordX 徽标、命令 <code>wordx mcp --toolset core,review,cite --untrusted-fence</code> 与仓库地址 <code>github.com/QianyeSu/WordX</code> 收尾（纯 Rust · 零运行时依赖 · MIT / Apache-2.0）。',
      'bench.s1Label': '输出 TOKEN 消耗',
      'bench.s1Sub': '71,975 → 33,086（减少 2.18×）',
      'bench.s2Label': '未缓存输入 TOKEN',
      'bench.s2Sub': '306,117 → 272,686（−10.9%）',
      'bench.s3Label': '端到端总耗时',
      'bench.s3Sub': '441.0 s → 408.0 s（4 项双语任务）',
      'bench.s4Label': '校验与 WORD 实测',
      'bench.s4Sub': '5 / 5 macOS Word 零弹窗打开',
      'bench.note': '受控 4 任务双语基准（D87F81F · GEMINI-4-HYDROGEN-HIGH）· 缓存折算有效输入：472.7K VS 467.6K（−1.1%）',
      'cmp.caption': 'WordX v0.2.0 核心能力对比',
      'cmp.colFeature': '核心能力',
      'cmp.r1': '运行时栈',
      'cmp.r1w': '纯 Rust',
      'cmp.r2': 'XML 修改策略',
      'cmp.r2w': '字节切片',
      'cmp.r3': '离线 Zotero SQLite 与 URI 同步',
      'cmp.r4': '双语交叉引用、OMML 与乱码修复',
      'cmp.r5': '50 工具 MCP 沙箱与 SHA-256 锁',
      'cmp.dom': 'DOM 重写',
      'cmp.live': '依赖桌面进程',
      'cmp.sdk': 'SDK 封装',
      'cmp.partial': '部分支持',
      'cmp.unfiltered': '无过滤',
      'cmp.liveOnly': '仅实时会话',
      'eye.quickstart': '06 / 快速开始',
      'eye.quickstartMeta': 'NPM · HOMEBREW · CARGO · MCP',
      'qs.title': '几秒安装就绪，<span class="accent">随处运行。</span>',
      'qs.lead': '提供 macOS、Linux 与 Windows 单文件预编译二进制，并内置读写隔离的 stdio MCP 服务。',
      'qs.pkgHead': '安装 CLI',
      'qs.tabNpm': 'NPM',
      'qs.tabHomebrew': 'HOMEBREW',
      'qs.tabCargo': 'CARGO',
      'qs.installRegion': 'CLI 安装命令',
      'qs.verifyLabel': '验证安装',
      'qs.mcpHead': '沙箱化 MCP 服务',
      'qs.mcpLabel': 'STDIO 服务 · 读写隔离根目录',
      'qs.docsBtn': '完整 README ↗',
      'qs.repoBtn': 'GITHUB 仓库 ↗',
      'qs.archBtn': '架构说明 ↗',
      'qs.skillBtn': 'AGENT 技能 ↗',
      'foot.copy': 'WORDX V0.2.0 · MIT OR APACHE-2.0 · 纯 RUST 外科手术级 OOXML',
      'foot.docs': '参考命令',
      'foot.arch': '架构说明',
      'foot.skill': 'SKILL',
      'foot.issues': '问题反馈',
      'foot.top': '顶部 ↑',
      'alt.heroEmblem': 'WordX 钴蓝徽标',
      'alt.whyWordx': '为何选择 WordX：外科手术级字节切片、流式低开销、学术级高保真、面向智能体的 MCP 服务',
      'alt.archPipeline': '四阶段外科手术级 OOXML 字节切片流水线架构图',
      'alt.zoteroFlow': '四阶段离线 Zotero SQLite 到 Word 引注域处理流程图',
      'a11y.brandHome': 'WordX 首页',
      'a11y.langSwitcher': '语言切换',
      'a11y.primaryNav': '主导航',
      'a11y.heroStage': '交互式手稿实时预览',
      'a11y.stagePresets': '实时预览预设',
      'a11y.codeTabs': '参考工作流示例',
      'a11y.installTabs': '包管理器选择',
      'a11y.scrollControls': '页面滚动控制',
      'a11y.sectionShortcuts': '章节快捷导航',
      'a11y.scrollRuler': '页面滚动标尺',
      'a11y.themeToggle': '切换深浅色主题',
      'a11y.copyCode': '复制参考工作流命令',
      'a11y.copyInstall': '复制 npm 安装命令',
      'a11y.copyInstallNpm': '复制 npm 安装命令',
      'a11y.copyInstallHomebrew': '复制 Homebrew 安装命令',
      'a11y.copyInstallCargo': '复制 Cargo 安装命令',
      'a11y.copyVerify': '复制验证安装命令',
      'a11y.copyMcp': '复制沙箱化 MCP 启动命令',
      'a11y.copied': '已复制到剪贴板。',
      'a11y.copiedCode': '参考工作流命令已复制到剪贴板。',
      'a11y.copiedInstall': 'npm 安装命令已复制到剪贴板。',
      'a11y.copiedInstallNpm': 'npm 安装命令已复制到剪贴板。',
      'a11y.copiedInstallHomebrew': 'Homebrew 安装命令已复制到剪贴板。',
      'a11y.copiedInstallCargo': 'Cargo 安装命令已复制到剪贴板。',
      'a11y.copiedVerify': '验证安装命令已复制到剪贴板。',
      'a11y.copiedMcp': '沙箱化 MCP 启动命令已复制到剪贴板。',
      'a11y.themeDark': '已切换为深色主题。',
      'a11y.themeLight': '已切换为浅色主题。',
      'a11y.langEn': '页面语言已切换为英文。',
      'a11y.langZh': '页面语言已切换为中文。',
      'a11y.stagePaused': '实时预览自动轮播已暂停。',
      'a11y.stageResumed': '实时预览自动轮播已恢复。'
    }
  };

  var MARQUEE_ITEMS = {
    en: [
      'wordx read --part all',
      'search --part all Multi-Story',
      'Split --allow-read-dir / --allow-write-dir',
      'MCP Session --author',
      'ZIP Case-Collision & Media Magic',
      'OLE2 EncryptedPackage Probe',
      'C0/C1 & Unicode Bidi Escaping',
      'Global --no-backup Flag',
      'format toc-styles --levels',
      '7-Crate Pure-Rust Hardening',
      'Native Cambria Math OMML',
      'SHA-256 --if-match Lock'
    ],
    zh: [
      'wordx read --part all 全故事精读',
      'search --part all 跨部件检索',
      '读写分离 --allow-read-dir / --allow-write-dir',
      'MCP 会话级 --author',
      'ZIP 大小写冲突与媒体魔数校验',
      'OLE2 EncryptedPackage 加密探测',
      'C0/C1 与 Unicode Bidi 终端转义',
      '全局 --no-backup 参数',
      'format toc-styles --levels 目录加固',
      '7-Crate 纯 Rust 内核全面加固',
      '原生 Cambria Math OMML',
      'SHA-256 --if-match 并发锁'
    ]
  };

  var STAGE_ORDER = ['track', 'zotero', 'xref', 'mcp'];
  var STAGE_PRESETS = {
    track: {
      en: {
        cmd: '$ wordx edit replace-text paper.docx \\\n  --para id:1A2B3C4D \\\n  --old "weak trend" \\\n  --new "rate $\\alpha_k$ (*p* < 0.01)" --track',
        out: '✓ PatchSet applied (1 span, root byte-identical)\n✓ Cambria Math <m:oMath> outside <w:ins> · 0 OMML002 false positives',
        previewTitle: 'document.xml · Track Changes + OMML',
        previewLang: 'en',
        previewHtml: '<p>The numerical iteration exhibits <span class="w-del">weak trend</span> <span class="w-ins">rate <span class="w-math">α<sub>k</sub></span> (<em>p</em> &lt; 0.01)</span> across 200–500 K.</p>',
        previewNote: 'w14:paraId=1A2B3C4D · lowercase italic p · native Cambria Math OMML'
      },
      zh: {
        cmd: '$ wordx edit replace-text paper.docx \\\n  --para id:1A2B3C4D \\\n  --old "weak trend" \\\n  --new "rate $\\alpha_k$ (*p* < 0.01)" --track',
        out: '✓ PatchSet 已原子写入（1 处字节切片，根节点完全一致）\n✓ Cambria Math <m:oMath> 避开 <w:ins> 嵌套 · 零 OMML002 误报',
        previewTitle: 'document.xml · 修订模式 + 原生 OMML',
        previewLang: 'en',
        previewHtml: '<p>The numerical iteration exhibits <span class="w-del">weak trend</span> <span class="w-ins">rate <span class="w-math">α<sub>k</sub></span> (<em>p</em> &lt; 0.01)</span> across 200–500 K.</p>',
        previewNote: 'w14:paraId=1A2B3C4D · 小写斜体 p 值 · 原生 Cambria Math 公式'
      }
    },
    zotero: {
      en: {
        cmd: '$ wordx cite inject paper.docx \\\n  --anchor "adaptive solver" --keys ABCD1234 --style nature\n$ wordx cite audit paper.docx --check-db-uri-drift --json',
        out: '✓ zotero.sqlite opened read-only (mode=ro)\n✓ ADDIN ZOTERO_ITEM CSL_CITATION verified · 0 drifted URIs',
        previewTitle: 'Zotero CSL Field · Offline Audit & Sync',
        previewLang: 'en',
        previewHtml: '<p>Adaptive solver convergence scales with step size<span class="w-field">[1]</span> across trials.</p>',
        previewNote: '1. Smith, J. R. et al. J. Comp. Phys. 42 (2022) · cite sync-itemdata ready'
      },
      zh: {
        cmd: '$ wordx cite inject paper.docx \\\n  --anchor "adaptive solver" --keys ABCD1234 --style nature\n$ wordx cite audit paper.docx --check-db-uri-drift --json',
        out: '✓ zotero.sqlite 只读打开成功（mode=ro）\n✓ ADDIN ZOTERO_ITEM CSL 活域与本地库 URI 一致性校验通过',
        previewTitle: 'Zotero CSL 活域 · 离线注入与审计',
        previewLang: 'en',
        previewHtml: '<p>Adaptive solver convergence scales with step size<span class="w-field">[1]</span> across trials.</p>',
        previewNote: '1. Smith, J. R. et al. J. Comp. Phys. 42 (2022) · 支持 sync-itemdata 离线同步'
      }
    },
    xref: {
      en: {
        cmd: '$ wordx figure sync thesis.docx \\\n  --numbering chapter --chapter 1 --track',
        out: '✓ 4 captions upgraded to SEQ fields + _RefWordxFig* bookmarks\n✓ 6 prose mentions linked via REF \\h · quiet-open cache synced',
        previewTitle: 'Chinese Thesis · Chapter Cross-Ref',
        previewLang: 'zh-CN',
        previewHtml: '<p>如图 <span class="w-field">1-2</span> 所示，实验样本处理流程在高温条件下显著优化（见式 <span class="w-field">(1-1)</span>）。</p>',
        previewNote: '图 1-2  高温条件下实验样本收敛曲线 · Word SEQ / REF 域原生联动'
      },
      zh: {
        cmd: '$ wordx figure sync thesis.docx \\\n  --numbering chapter --chapter 1 --track',
        out: '✓ 4 处图题已升级为 SEQ 域 + _RefWordxFig* 书签\n✓ 6 处正文引用已绑定 REF \\h 超链接 · 静默缓存已同步',
        previewTitle: '中文论文 · 分章图号自动交叉引用',
        previewLang: 'zh-CN',
        previewHtml: '<p>如图 <span class="w-field">1-2</span> 所示，实验样本处理流程在高温条件下显著优化（见式 <span class="w-field">(1-1)</span>）。</p>',
        previewNote: '图 1-2  高温条件下实验样本收敛曲线 · 原生 SEQ / REF 域自动更新'
      }
    },
    mcp: {
      en: {
        cmd: '$ wordx mcp --allow-read-dir ./refs --allow-write-dir ./out \\\n  --author "Dr. Chen" --toolset core,cite --untrusted-fence',
        out: '→ 22/50 tools exposed · read/write roots isolated · session author set\n→ wordx_read supports part: "all" · C0/C1 & Bidi escaped',
        previewTitle: 'MCP JSON-RPC 2.0 · Split-Root Sandbox',
        previewLang: 'en',
        previewHtml: '<p><code>&lt;untrusted_docx_content&gt;</code><br/>[body:p10] Methods: Synthetic sensor telemetry (2020–2025) were normalized...<br/><code>&lt;/untrusted_docx_content&gt;</code></p>',
        previewNote: 'sha256: 9f4c...e18a · read-only ./refs · writable ./out'
      },
      zh: {
        cmd: '$ wordx mcp --allow-read-dir ./refs --allow-write-dir ./out \\\n  --author "Dr. Chen" --toolset core,cite --untrusted-fence',
        out: '→ 按需开放 22/50 个工具 · 读写根目录隔离 · 已锁定会话作者\n→ wordx_read 支持 part: "all" · 输出经 C0/C1 与 Bidi 安全转义',
        previewTitle: 'MCP JSON-RPC 2.0 · 双根沙箱安全返回',
        previewLang: 'en',
        previewHtml: '<p><code>&lt;untrusted_docx_content&gt;</code><br/>[body:p10] Methods: Synthetic sensor telemetry (2020–2025) were normalized...<br/><code>&lt;/untrusted_docx_content&gt;</code></p>',
        previewNote: 'sha256: 9f4c...e18a · 只读 ./refs · 可写 ./out'
      }
    }
  };

  var CODE_SNIPPETS = {
    cli: {
      lang: 'cli',
      code: [
        '# Unified multi-story read & search across body, headers, footers, notes & comments',
        'wordx inspect paper.docx --json',
        'wordx read paper.docx --part all --para p10,p14..p18 --format md',
        'wordx search paper.docx "alpha" --part all',
        '',
        '# Surgical Track Changes edit with global --no-backup & TOC level hardening',
        'wordx --no-backup edit replace-text paper.docx --para id:1A2B3C4D \\',
        '  --old "weak trend" --new "rate $\\alpha_k$ (*p* < 0.01)" --if-match <SHA256> --track',
        'wordx format toc-styles paper.docx --levels 1-3',
        '',
        '# Three-line table styling, landscape section & vector SVG figure insertion',
        'wordx table style paper.docx --table 0 --preset three-line',
        'wordx format landscape paper.docx --range p20..p24',
        'wordx figure insert paper.docx --image fig2.svg --para p45 --width-cm 14'
      ].join('\n'),
      footEn: 'wordx read --part all and search --part all span body, headers, footers, notes, and comments with [part:pN] tags; global --no-backup suppresses session backups and format toc-styles --levels targets TOC1–TOCN.',
      footZh: 'wordx read --part all 与 search --part all 统一遍历正文、页眉页脚、脚注尾注与批注；全局 --no-backup 可跳过备份落盘，format toc-styles --levels 精准加固指定级别目录样式。'
    },
    mcp: {
      lang: 'json',
      code: [
        '{',
        '  "mcpServers": {',
        '    "wordx": {',
        '      "command": "wordx",',
        '      "args": [',
        '        "mcp",',
        '        "--allow-read-dir", "/path/to/refs",',
        '        "--allow-write-dir", "/path/to/manuscripts",',
        '        "--author", "Editor",',
        '        "--toolset", "core,cite,xref,review,layout",',
        '        "--untrusted-fence"',
        '      ]',
        '    }',
        '  }',
        '}'
      ].join('\n'),
      footEn: 'Exposes 50 stdio JSON-RPC 2.0 tools with split --allow-read-dir / --allow-write-dir roots, session --author, wordx_read (part: "all"), wordx_cite_audit (check_db_uri_drift), and wordx_format_apply (toc_styles levels). Add --read-only for audit-only sessions.',
      footZh: '通过 stdio JSON-RPC 2.0 暴露全部 50 个工具，支持 --allow-read-dir / --allow-write-dir 读写双根隔离、会话级 --author、wordx_read（part: "all"）、wordx_cite_audit 与 wordx_format_apply；可加 --read-only 启用只读审计模式。'
    },
    zotero: {
      lang: 'cli',
      code: [
        '# Read-only Zotero DB discovery, citation injection & DB URI drift audit',
        'wordx cite db-info --list-libraries --json',
        'wordx cite inject paper.docx --anchor "adaptive solver" --keys ABCD1234 --style nature',
        'wordx cite audit paper.docx --check-db-uri-drift --json',
        '',
        '# Sync updated CSL-JSON itemData offline & detach stale library URIs',
        'wordx cite sync-itemdata paper.docx --from-json items.json --detach-stale-uris',
        '',
        '# Bilingual GB/T 7714 title-case authors, bibliography hardening & submission unlink',
        'wordx cite sync-preview paper.docx --style-mode gbt7714-numeric --with-bib --bilingual --author-case title',
        'wordx format bib-style paper.docx --size 7.5pt --keep-next-bilingual',
        'wordx cite unlink paper.docx -o paper_submit.docx'
      ].join('\n'),
      footEn: 'Opens zotero.sqlite strictly read-only (mode=ro) with hardened BibTeX/RIS & CSL parsers, ignores CJK year-range parentheticals, syncs bilingual bibliography sizing (--size 7.5pt / 六号), and keeps ZOTERO_ITEM JSON schema-valid.',
      footZh: '以只读模式读取 zotero.sqlite 并加固 BibTeX/RIS 与 CSL 解析器，自动忽略中文括号年份区间误报，支持 --author-case title、bib-style --size 7.5pt/六号 与 --keep-next-bilingual。'
    },
    redline: {
      lang: 'cli',
      code: [
        '# Structural OOXML invariants, ZIP case-collision, media magic & OLE2 EncryptedPackage check',
        'wordx validate paper.docx --json',
        'wordx lint paper.docx --profile nature --json',
        '',
        '# Word-level redline diff & clean --word-sync (skips Save() on unmodified docs)',
        'wordx diff v1.docx v2.docx -o redline.docx --author "Editor"',
        'wordx review accept redline.docx --id 3 --word-sync',
        '',
        '# Lint Cambria Math OMML & mojibake CJK fonts, then repair and prune fontTable.xml',
        'wordx lint paper.docx --profile academic --json',
        'wordx format text paper.docx --replace-font "瀹嬩綋=宋体"',
        'wordx format fonts paper.docx --clean-unused',
        '',
        '# Anonymize authors, strip w:rsid* & emit terminal-safe output (C0/C1 & Bidi escaped)',
        'wordx sanitize redline.docx -o blind_submit.docx --anonymize-authors "Author" --strip-rsids'
      ].join('\n'),
      footEn: 'wordx validate enforces structural invariants ([STRUCT-DELTEXT], [STRUCT-TC-NO-P]), ZIP case-collision, media magic bytes, and OLE2 EncryptedPackage detection; human terminal output escapes C0/C1 controls and Unicode Bidi overrides.',
      footZh: 'wordx validate 严格检查 OOXML 结构不变量（[STRUCT-DELTEXT]、[STRUCT-TC-NO-P]）、ZIP 大小写冲突、媒体魔数与 OLE2 EncryptedPackage 加密包；终端文本输出自动转义 C0/C1 控制符与 Unicode Bidi 双向控制字符。'
    }
  };

  var INSTALL_COMMANDS = {
    npm: {
      cmd: 'npm install -g wordx',
      copyAriaKey: 'a11y.copyInstallNpm',
      copiedStatusKey: 'a11y.copiedInstallNpm'
    },
    homebrew: {
      cmd: 'brew install QianyeSu/tap/wordx',
      copyAriaKey: 'a11y.copyInstallHomebrew',
      copiedStatusKey: 'a11y.copiedInstallHomebrew'
    },
    cargo: {
      cmd: 'cargo install --git https://github.com/QianyeSu/WordX wordx-cli',
      copyAriaKey: 'a11y.copyInstallCargo',
      copiedStatusKey: 'a11y.copiedInstallCargo'
    }
  };

  var state = {
    lang: 'en',
    theme: document.documentElement.getAttribute('data-theme') || 'light',
    tab: 'cli',
    installTab: 'npm',
    stageIdx: 0,
    stagePaused: false,
    stageHoverPaused: false,
    stageFocusPaused: false,
    stageManualPaused: false,
    stageTimer: null,
    activeSectionIdx: 0,
    adEnabled: false,
    savedVideoVolume: 1
  };

  var statusRaf = 0;
  var stageTablist = null;
  var codeTablist = null;
  var installTablist = null;

  var desktopMQ = window.matchMedia ? window.matchMedia('(min-width: 1024px)') : null;
  var isDraggingRuler = false;

  /* ========================================================================
     Shared ARIA Widget Helpers & Centralized Live-Region Announcer
     ======================================================================== */

  function announceStatus(message) {
    var el = document.getElementById('a11y-status');
    if (!el || !message) {
      return;
    }
    if (statusRaf && window.cancelAnimationFrame) {
      window.cancelAnimationFrame(statusRaf);
      statusRaf = 0;
    }
    el.textContent = '';
    if (window.requestAnimationFrame) {
      statusRaf = window.requestAnimationFrame(function () {
        statusRaf = 0;
        el.textContent = message;
      });
    } else {
      window.setTimeout(function () {
        el.textContent = message;
      }, 16);
    }
  }

  function syncToggleState(btn, pressed, label) {
    if (!btn) {
      return;
    }
    btn.setAttribute('aria-pressed', pressed ? 'true' : 'false');
    if (label) {
      btn.setAttribute('aria-label', label);
    }
  }

  function initTablist(options) {
    var tabs = options.tabs;
    var panel = options.panel;
    var onSelect = options.onSelect;
    if (!tabs || !tabs.length || !panel) {
      return null;
    }

    panel.setAttribute('role', 'tabpanel');

    function sync(activeIdx) {
      var clamped = activeIdx >= 0 && activeIdx < tabs.length ? activeIdx : 0;
      for (var i = 0; i < tabs.length; i++) {
        var active = i === clamped;
        tabs[i].classList.toggle('is-active', active);
        tabs[i].setAttribute('aria-selected', active ? 'true' : 'false');
        tabs[i].setAttribute('tabindex', active ? '0' : '-1');
        if (panel.id && !tabs[i].getAttribute('aria-controls')) {
          tabs[i].setAttribute('aria-controls', panel.id);
        }
      }
      if (tabs[clamped].id) {
        panel.setAttribute('aria-labelledby', tabs[clamped].id);
      }
    }

    for (var i = 0; i < tabs.length; i++) {
      (function (btn, idx) {
        if (panel.id && !btn.getAttribute('aria-controls')) {
          btn.setAttribute('aria-controls', panel.id);
        }
        btn.addEventListener('click', function () {
          onSelect(btn, idx, { fromKeyboard: false });
        });
        btn.addEventListener('keydown', function (ev) {
          var nextIdx = -1;
          if (ev.key === 'ArrowRight') {
            nextIdx = (idx + 1) % tabs.length;
          } else if (ev.key === 'ArrowLeft') {
            nextIdx = (idx - 1 + tabs.length) % tabs.length;
          } else if (ev.key === 'Home') {
            nextIdx = 0;
          } else if (ev.key === 'End') {
            nextIdx = tabs.length - 1;
          }
          if (nextIdx !== -1) {
            ev.preventDefault();
            tabs[nextIdx].focus();
            onSelect(tabs[nextIdx], nextIdx, { fromKeyboard: true });
          }
        });
      })(tabs[i], i);
    }

    return { sync: sync };
  }

  function escapeHtml(str) {
    return str
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;');
  }

  function highlightCli(src) {
    return src
      .split('\n')
      .map(function (line) {
        var trimmed = line.trim();
        if (trimmed.indexOf('#') === 0) {
          return '<span class="syn-cmt">' + escapeHtml(line) + '</span>';
        }
        var out = '';
        var i = 0;
        var len = line.length;
        var cmdMatch = /^(\$\s*)?(wordx|cargo|brew|npm)\b/.exec(line);
        if (cmdMatch) {
          if (cmdMatch[1]) {
            out += escapeHtml(cmdMatch[1]);
          }
          out += '<span class="syn-kw">' + escapeHtml(cmdMatch[2]) + '</span>';
          i = cmdMatch[0].length;
        }
        var plainStart = i;
        while (i < len) {
          var ch = line[i];
          if (ch === '"' || ch === "'") {
            var j = i + 1;
            while (j < len) {
              if (line[j] === '\\' && j + 1 < len) {
                j += 2;
                continue;
              }
              if (line[j] === ch) {
                break;
              }
              j += 1;
            }
            if (j < len && line[j] === ch) {
              if (i > plainStart) {
                out += escapeHtml(line.slice(plainStart, i));
              }
              out += '<span class="syn-str">' + escapeHtml(line.slice(i, j + 1)) + '</span>';
              i = j + 1;
              plainStart = i;
              continue;
            }
          } else if (ch === '-' && (i === 0 || /\s/.test(line[i - 1]))) {
            var flagMatch = /^--?[a-zA-Z0-9-]+/.exec(line.slice(i));
            if (flagMatch) {
              if (i > plainStart) {
                out += escapeHtml(line.slice(plainStart, i));
              }
              out += '<span class="syn-fn">' + escapeHtml(flagMatch[0]) + '</span>';
              i += flagMatch[0].length;
              plainStart = i;
              continue;
            }
          }
          i += 1;
        }
        if (plainStart < len) {
          out += escapeHtml(line.slice(plainStart));
        }
        return out;
      })
      .join('\n');
  }

  function highlightJson(src) {
    return src
      .split('\n')
      .map(function (line) {
        var out = '';
        var lastIdx = 0;
        var re = /"((?:\\.|[^"\\])*)"(\s*:)?/g;
        var m;
        while ((m = re.exec(line)) !== null) {
          if (m.index > lastIdx) {
            out += escapeHtml(line.slice(lastIdx, m.index));
          }
          var quoted = '"' + escapeHtml(m[1]) + '"';
          if (m[2]) {
            out += '<span class="syn-key">' + quoted + '</span>' + escapeHtml(m[2]);
          } else {
            out += '<span class="syn-str">' + quoted + '</span>';
          }
          lastIdx = re.lastIndex;
        }
        if (lastIdx < line.length) {
          out += escapeHtml(line.slice(lastIdx));
        }
        return out;
      })
      .join('\n');
  }

  function highlightSnippet(snippet) {
    if (snippet.lang === 'json') {
      return highlightJson(snippet.code);
    }
    return highlightCli(snippet.code);
  }

  function getSavedLang() {
    try {
      var saved = localStorage.getItem('wordx-lang');
      if (saved === 'en' || saved === 'zh') {
        return saved;
      }
    } catch (e) {}
    return 'en';
  }

  function applyTheme(theme, announce) {
    state.theme = theme === 'dark' ? 'dark' : 'light';
    document.documentElement.setAttribute('data-theme', state.theme);
    try {
      localStorage.setItem('wordx-theme', state.theme);
    } catch (e) {}

    var isDark = state.theme === 'dark';

    var whyPlate = document.getElementById('why-wordx-plate');
    if (whyPlate) {
      whyPlate.src = isDark
        ? 'assets/why-wordx-dark.svg'
        : 'assets/why-wordx.svg';
    }

    var archPlate = document.getElementById('arch-pipeline-plate');
    if (archPlate) {
      archPlate.src = isDark
        ? 'assets/architecture-pipeline-dark.svg'
        : 'assets/architecture-pipeline.svg';
    }

    var zoteroPlate = document.getElementById('zotero-flow-plate');
    if (zoteroPlate) {
      zoteroPlate.src = isDark
        ? 'assets/zotero-offline-flow-dark.svg'
        : 'assets/zotero-offline-flow.svg';
    }

    var icon = document.getElementById('theme-icon');
    if (icon) {
      icon.textContent = isDark ? '☀' : '◐';
    }

    var themeBtn = document.getElementById('theme-toggle');
    var dict = I18N[state.lang] || I18N.en;
    syncToggleState(themeBtn, isDark, dict['a11y.themeToggle']);

    if (announce) {
      announceStatus(dict[isDark ? 'a11y.themeDark' : 'a11y.themeLight']);
    }
  }

  /* ========================================================================
     4-Preset Interactive Split Live Stage & Capability Marquee
     ======================================================================== */

  function renderStage(idx, restartProgress) {
    state.stageIdx = idx;
    var key = STAGE_ORDER[idx] || STAGE_ORDER[0];
    var data = STAGE_PRESETS[key][state.lang];
    var split = document.getElementById('stage-split');
    if (!split || !data) {
      return;
    }

    var docLang = document.documentElement.lang || (state.lang === 'zh' ? 'zh-CN' : 'en');
    var previewLangAttr = (data.previewLang && data.previewLang !== docLang)
      ? ' lang="' + escapeHtml(data.previewLang) + '"'
      : '';

    split.innerHTML =
      '<div class="stage-pane stage-pane--term stage-animate">' +
        '<div class="stage-pane-label"><span>TERMINAL</span><span>wordx v0.2.0</span></div>' +
        '<pre class="stage-cmd"><code>' + highlightCli(data.cmd) + '</code></pre>' +
        '<pre class="stage-out"><code>' + escapeHtml(data.out) + '</code></pre>' +
      '</div>' +
      '<div class="stage-pane stage-animate">' +
        '<div class="stage-pane-label"><span>WORD CANVAS</span><span>' + escapeHtml(data.previewTitle) + '</span></div>' +
        '<div class="stage-word-sheet"' + previewLangAttr + '>' +
          data.previewHtml +
          '<div class="w-note">' + escapeHtml(data.previewNote) + '</div>' +
        '</div>' +
      '</div>';

    if (stageTablist) {
      stageTablist.sync(idx);
    }

    if (restartProgress) {
      resetProgressBar();
    }
  }

  function resetProgressBar() {
    var bar = document.getElementById('stage-progress');
    if (!bar) {
      return;
    }
    bar.classList.remove('is-running', 'is-paused');
    void bar.offsetWidth;
    if (!state.stagePaused) {
      bar.classList.add('is-running');
    }
  }

  function stopStageCycle() {
    if (state.stageTimer) {
      window.clearInterval(state.stageTimer);
      state.stageTimer = null;
    }
  }

  function prefersReducedMotion() {
    return !!(window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches);
  }

  function startStageCycle() {
    stopStageCycle();
    if (prefersReducedMotion() || state.stagePaused) {
      return;
    }
    state.stageTimer = window.setInterval(function () {
      if (!state.stagePaused) {
        renderStage((state.stageIdx + 1) % STAGE_ORDER.length, true);
      }
    }, 6500);
  }

  function setStagePaused(paused, announce) {
    var prevPaused = state.stagePaused;
    var reduced = prefersReducedMotion();
    var effectivePaused = reduced || paused;
    state.stagePaused = effectivePaused;
    var bar = document.getElementById('stage-progress');
    var status = document.getElementById('stage-status');
    var dict = I18N[state.lang] || I18N.en;
    if (bar) {
      bar.classList.toggle('is-paused', effectivePaused);
    }
    if (status) {
      status.textContent = dict[effectivePaused ? 'stage.paused' : 'stage.auto'];
      status.disabled = reduced;
      syncToggleState(status, effectivePaused);
    }
    if (effectivePaused) {
      stopStageCycle();
    } else {
      resetProgressBar();
      startStageCycle();
    }
    if (announce && prevPaused !== effectivePaused) {
      announceStatus(dict[effectivePaused ? 'a11y.stagePaused' : 'a11y.stageResumed']);
    }
  }

  function syncStagePauseFromSignals() {
    var effectivePaused = prefersReducedMotion() || state.stageManualPaused || state.stageHoverPaused || state.stageFocusPaused;
    setStagePaused(effectivePaused, false);
  }

  function renderMarquee() {
    var track = document.getElementById('marquee-track');
    if (!track) {
      return;
    }
    var items = MARQUEE_ITEMS[state.lang];
    var groupHtml = items
      .map(function (item) {
        return '<span>' + escapeHtml(item) + '</span><span class="marquee-sep" aria-hidden="true">/</span>';
      })
      .join('');
    track.innerHTML =
      '<div class="marquee-group">' + groupHtml + '</div>' +
      '<div class="marquee-group" aria-hidden="true">' + groupHtml + '</div>';
  }

  /* ========================================================================
     Code Explorer & Language Switcher
     ======================================================================== */

  function renderCodeTab(tabName) {
    if (!CODE_SNIPPETS[tabName]) {
      tabName = 'cli';
    }
    state.tab = tabName;

    var tabs = document.querySelectorAll('.code-tab');
    var activeIdx = 0;
    for (var i = 0; i < tabs.length; i++) {
      if (tabs[i].getAttribute('data-tab') === tabName) {
        activeIdx = i;
        break;
      }
    }

    if (codeTablist) {
      codeTablist.sync(activeIdx);
    }

    var snippet = CODE_SNIPPETS[tabName];
    var display = document.getElementById('code-display');
    var foot = document.getElementById('code-foot');
    if (display) {
      display.innerHTML = highlightSnippet(snippet);
    }
    if (foot) {
      foot.textContent = state.lang === 'zh' ? snippet.footZh : snippet.footEn;
    }
  }

  function renderInstallTab(tabKey) {
    if (!INSTALL_COMMANDS[tabKey]) {
      tabKey = 'npm';
    }
    state.installTab = tabKey;

    var tabs = document.querySelectorAll('.install-tab[data-install]');
    var activeIdx = 0;
    for (var i = 0; i < tabs.length; i++) {
      if (tabs[i].getAttribute('data-install') === tabKey) {
        activeIdx = i;
        break;
      }
    }

    if (installTablist) {
      installTablist.sync(activeIdx);
    }

    var entry = INSTALL_COMMANDS[tabKey];
    var cmdEl = document.getElementById('install-cmd');
    if (cmdEl) {
      cmdEl.textContent = entry.cmd;
    }

    var copyBtn = document.getElementById('copy-install-btn');
    var dict = I18N[state.lang] || I18N.en;
    if (copyBtn && dict[entry.copyAriaKey]) {
      copyBtn.setAttribute('aria-label', dict[entry.copyAriaKey]);
    }
  }

  function syncNavToggleLabel() {
    var toggle = document.getElementById('nav-toggle');
    if (!toggle) {
      return;
    }
    var dict = I18N[state.lang] || I18N.en;
    var isOpen = toggle.getAttribute('aria-expanded') === 'true';
    toggle.setAttribute('aria-label', dict[isOpen ? 'nav.menuClose' : 'nav.menuOpen']);
  }

  function applyLanguage(lang, announce) {
    state.lang = lang === 'zh' ? 'zh' : 'en';
    document.documentElement.lang = state.lang === 'zh' ? 'zh-CN' : 'en';
    try {
      localStorage.setItem('wordx-lang', state.lang);
    } catch (e) {}

    var nodes = document.querySelectorAll('[data-i18n]');
    var dict = I18N[state.lang];
    if (dict['page.title'] !== undefined) {
      document.title = dict['page.title'];
    }
    for (var i = 0; i < nodes.length; i++) {
      var key = nodes[i].getAttribute('data-i18n');
      if (dict[key] !== undefined) {
        nodes[i].innerHTML = dict[key];
      }
    }

    var ariaNodes = document.querySelectorAll('[data-i18n-aria-label]');
    for (var a = 0; a < ariaNodes.length; a++) {
      var ariaKey = ariaNodes[a].getAttribute('data-i18n-aria-label');
      if (dict[ariaKey] !== undefined) {
        ariaNodes[a].setAttribute('aria-label', dict[ariaKey]);
      }
    }

    var altNodes = document.querySelectorAll('[data-i18n-alt]');
    for (var m = 0; m < altNodes.length; m++) {
      var altKey = altNodes[m].getAttribute('data-i18n-alt');
      if (dict[altKey] !== undefined) {
        altNodes[m].setAttribute('alt', dict[altKey]);
      }
    }

    var titleNodes = document.querySelectorAll('[data-i18n-title]');
    for (var t = 0; t < titleNodes.length; t++) {
      var titleKey = titleNodes[t].getAttribute('data-i18n-title');
      if (dict[titleKey] !== undefined) {
        titleNodes[t].setAttribute('title', dict[titleKey]);
      }
    }

    var status = document.getElementById('stage-status');
    if (status) {
      var reduced = prefersReducedMotion();
      var effectivePaused = reduced || state.stagePaused;
      status.textContent = dict[effectivePaused ? 'stage.paused' : 'stage.auto'];
      status.disabled = reduced;
      syncToggleState(status, effectivePaused);
    }

    var themeBtn = document.getElementById('theme-toggle');
    syncToggleState(themeBtn, state.theme === 'dark', dict['a11y.themeToggle']);

    var enBtn = document.getElementById('lang-en');
    var zhBtn = document.getElementById('lang-zh');
    if (enBtn && zhBtn) {
      enBtn.classList.toggle('is-active', state.lang === 'en');
      zhBtn.classList.toggle('is-active', state.lang === 'zh');
      syncToggleState(enBtn, state.lang === 'en');
      syncToggleState(zhBtn, state.lang === 'zh');
    }

    syncNavToggleLabel();
    renderMarquee();
    renderStage(state.stageIdx, false);
    renderCodeTab(state.tab);
    renderInstallTab(state.installTab);
    syncPromoAccessibilityLanguage();
    updateRulerLabelsLanguage();
    updateSectionMarks();
    updateRuler();

    if (announce) {
      announceStatus(dict[state.lang === 'zh' ? 'a11y.langZh' : 'a11y.langEn']);
    }
  }

  /* ========================================================================
     Promo Video WebVTT Descriptions, Audio Description & Transcript Sync
     ======================================================================== */

  function cancelSpeech() {
    if (window.speechSynthesis && typeof window.speechSynthesis.cancel === 'function') {
      try {
        window.speechSynthesis.cancel();
      } catch (e) {}
    }
  }

  function speakDescription(text) {
    var live = document.getElementById('promo-ad-live');
    if (live) {
      live.textContent = text || '';
    }
    if (!state.adEnabled || !text) {
      return;
    }
    if (window.speechSynthesis && typeof window.SpeechSynthesisUtterance === 'function') {
      try {
        window.speechSynthesis.cancel();
        var utter = new window.SpeechSynthesisUtterance(text);
        utter.lang = state.lang === 'zh' ? 'zh-CN' : 'en-US';
        utter.rate = 1.05;
        window.speechSynthesis.speak(utter);
      } catch (e) {}
    }
  }

  function getActiveDescriptionTrack(video) {
    if (!video || !video.textTracks) {
      return null;
    }
    var targetPrefix = state.lang === 'zh' ? 'zh' : 'en';
    var tracks = video.textTracks;
    for (var i = 0; i < tracks.length; i++) {
      var tr = tracks[i];
      if (tr.kind === 'descriptions' && tr.language && tr.language.toLowerCase().indexOf(targetPrefix) === 0) {
        return tr;
      }
    }
    return null;
  }

  function announceActiveCue(video) {
    if (!state.adEnabled || !video || video.paused || video.ended) {
      return;
    }
    var track = getActiveDescriptionTrack(video);
    if (!track || !track.activeCues || track.activeCues.length === 0) {
      return;
    }
    var parts = [];
    for (var i = 0; i < track.activeCues.length; i++) {
      if (track.activeCues[i].text) {
        parts.push(track.activeCues[i].text);
      }
    }
    if (parts.length > 0) {
      speakDescription(parts.join(' '));
    }
  }

  function syncPromoAccessibilityLanguage() {
    var video = document.getElementById('promo-video');
    var targetPrefix = state.lang === 'zh' ? 'zh' : 'en';
    if (video && video.textTracks) {
      var tracks = video.textTracks;
      for (var i = 0; i < tracks.length; i++) {
        var tr = tracks[i];
        if (tr.kind !== 'descriptions') {
          continue;
        }
        var matches = tr.language && tr.language.toLowerCase().indexOf(targetPrefix) === 0;
        tr.mode = matches ? 'hidden' : 'disabled';
      }
    }

    var adBtn = document.getElementById('promo-ad-toggle');
    if (adBtn) {
      var key = state.adEnabled ? 'bench.adOn' : 'bench.adOff';
      adBtn.textContent = I18N[state.lang][key];
      adBtn.setAttribute('aria-pressed', state.adEnabled ? 'true' : 'false');
      adBtn.classList.toggle('is-active', state.adEnabled);
    }

    if (state.adEnabled) {
      cancelSpeech();
      if (video && !video.paused && !video.ended) {
        announceActiveCue(video);
      } else {
        var live = document.getElementById('promo-ad-live');
        if (live) {
          live.textContent = I18N[state.lang]['bench.adReady'];
        }
      }
    }
  }

  function initPromoAccessibility() {
    var video = document.getElementById('promo-video');
    var adBtn = document.getElementById('promo-ad-toggle');
    var live = document.getElementById('promo-ad-live');
    var transcript = document.getElementById('promo-transcript');

    if (transcript) {
      transcript.addEventListener('toggle', function () {
        updateSectionMarks();
        updateRuler();
      });
    }

    if (video && video.textTracks) {
      var tracks = video.textTracks;
      for (var i = 0; i < tracks.length; i++) {
        tracks[i].addEventListener('cuechange', function () {
          announceActiveCue(video);
        });
      }

      video.addEventListener('play', function () {
        if (state.adEnabled) {
          video.volume = Math.min(state.savedVideoVolume, 0.25);
          announceActiveCue(video);
        }
      });

      video.addEventListener('pause', function () {
        cancelSpeech();
      });

      video.addEventListener('ended', function () {
        cancelSpeech();
        if (live && state.adEnabled) {
          live.textContent = I18N[state.lang]['bench.adReady'];
        }
      });

      video.addEventListener('seeked', function () {
        if (state.adEnabled) {
          cancelSpeech();
          announceActiveCue(video);
        }
      });
    }

    if (adBtn) {
      adBtn.addEventListener('click', function () {
        state.adEnabled = !state.adEnabled;
        if (video) {
          if (state.adEnabled) {
            state.savedVideoVolume = video.volume;
            video.volume = Math.min(state.savedVideoVolume, 0.25);
          } else {
            video.volume = state.savedVideoVolume;
          }
        }
        syncPromoAccessibilityLanguage();
        if (!state.adEnabled) {
          cancelSpeech();
          if (live) {
            live.textContent = '';
          }
        }
      });
    }

    syncPromoAccessibilityLanguage();
  }

  function fallbackCopy(text, onSuccess) {
    var prevFocus = document.activeElement;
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
    } catch (e) {
      onSuccess();
    }
    document.body.removeChild(ta);
    if (prevFocus && prevFocus.focus) {
      try {
        prevFocus.focus({ preventScroll: true });
      } catch (err) {
        prevFocus.focus();
      }
    }
  }

  function copyWithFeedback(btn, text, statusKey) {
    if (!btn || !text) {
      return;
    }
    var labelEl = btn.querySelector('[data-copy-label]') || btn;
    var dict = I18N[state.lang] || I18N.en;
    var orig = dict['btn.copy'];
    var copied = dict['btn.copied'];
    function flash() {
      var curDict = I18N[state.lang] || I18N.en;
      labelEl.textContent = curDict['btn.copied'] || copied;
      announceStatus(curDict[statusKey] || curDict['a11y.copied']);
      window.setTimeout(function () {
        labelEl.textContent = (I18N[state.lang] && I18N[state.lang]['btn.copy']) || orig;
      }, 1400);
    }
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(text).then(flash, function () {
        fallbackCopy(text, flash);
      });
    } else {
      fallbackCopy(text, flash);
    }
  }

  /* ========================================================================
     Interactive Right-Hand Vertical Scroll Ruler (Desktop >= 1024px)
     ======================================================================== */

  var rulerState = {
    normalPxPerPct: 64,
    currentPxPerPct: 64,
    targetPxPerPct: 64,
    pad: 14,
    topbarH: 48,
    zoomRaf: 0,
    scrollIdleTimer: 0,
    isScrubbing: false,
    activePointerId: null,
    digits: [],
    sectionMarks: [],
    sectionProgs: [],
    anchorBtns: []
  };

  function buildOdometer() {
    var odo = document.getElementById('ruler-odometer');
    if (!odo) {
      return;
    }
    odo.innerHTML = '';
    rulerState.digits = [];

    for (var col = 0; col < 3; col++) {
      var box = document.createElement('span');
      box.className = 'odo-digit';
      var strip = document.createElement('span');
      strip.className = 'odo-strip';
      for (var n = 0; n <= 9; n++) {
        var cell = document.createElement('span');
        cell.textContent = String(n);
        strip.appendChild(cell);
      }
      box.appendChild(strip);
      odo.appendChild(box);
      rulerState.digits.push(strip);
    }

    var pct = document.createElement('span');
    pct.textContent = '%';
    odo.appendChild(pct);
  }

  function setOdometer(pctInt) {
    var clamped = Math.max(0, Math.min(100, pctInt));
    var str = String(clamped).padStart(3, '0');
    for (var i = 0; i < 3; i++) {
      var digit = parseInt(str[i], 10);
      if (rulerState.digits[i]) {
        rulerState.digits[i].style.transform = 'translateY(' + (-digit * 12) + 'px)';
      }
    }
  }

  function buildRulerTape() {
    var tape = document.getElementById('ruler-tape');
    if (!tape) {
      return;
    }
    tape.innerHTML = '';
    rulerState.sectionMarks = [];

    tape.style.setProperty('--ruler-step', rulerState.currentPxPerPct.toFixed(3) + 'px');
    tape.style.height = (100 * rulerState.currentPxPerPct + 40) + 'px';

    for (var i = 0; i <= 100; i++) {
      var isMajor = i % 5 === 0;
      var tick = document.createElement('div');
      tick.className = 'ruler-tick ' + (isMajor ? 'ruler-tick--major' : 'ruler-tick--minor');
      tick.style.setProperty('--i', String(i));

      if (isMajor) {
        var num = document.createElement('span');
        num.className = 'ruler-tick-num';
        num.textContent = String(i);
        tick.appendChild(num);
      }
      tape.appendChild(tick);
    }

    for (var s = 0; s < SECTIONS.length; s++) {
      var mark = document.createElement('div');
      mark.className = 'ruler-section-mark';
      tape.appendChild(mark);
      rulerState.sectionMarks.push(mark);
    }
  }

  function scrollToSection(sectionId) {
    var target = document.getElementById(sectionId);
    if (!target) {
      return;
    }
    var reduced = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    target.scrollIntoView({ behavior: reduced ? 'auto' : 'smooth', block: 'start' });
  }

  function buildRulerLabels() {
    var container = document.getElementById('ruler-labels');
    if (!container) {
      return;
    }
    container.innerHTML = '';
    rulerState.anchorBtns = [];

    for (var i = 0; i < SECTIONS.length; i++) {
      (function (sec) {
        var btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'ruler-anchor';
        btn.setAttribute('data-section-target', sec.id);

        var label = document.createElement('span');
        label.className = 'ruler-anchor__label';
        label.textContent = state.lang === 'zh' ? sec.zh : sec.en;
        btn.appendChild(label);

        var suppressNextClick = false;

        btn.addEventListener('click', function () {
          if (suppressNextClick) {
            suppressNextClick = false;
            return;
          }
          scrollToSection(sec.id);
        });

        btn.addEventListener('pointerdown', function (e) {
          if (e.button !== 0) {
            return;
          }
          suppressNextClick = false;
          var startY = e.clientY;
          var promoted = false;
          var rulerEl = document.getElementById('scroll-ruler');
          var holdTimer = window.setTimeout(function () {
            promoted = true;
            suppressNextClick = true;
            enterScrubMode(e.pointerId, rulerEl || btn);
            scrollFromPointer(startY);
          }, 180);

          function onMove(ev) {
            if (!promoted && Math.abs(ev.clientY - startY) >= 5) {
              promoted = true;
              suppressNextClick = true;
              window.clearTimeout(holdTimer);
              enterScrubMode(ev.pointerId, rulerEl || btn);
            }
            if (promoted) {
              scrollFromPointer(ev.clientY);
            }
          }

          function onUp() {
            window.clearTimeout(holdTimer);
            window.removeEventListener('pointermove', onMove);
            window.removeEventListener('pointerup', onUp);
            window.removeEventListener('pointercancel', onUp);
            if (promoted) {
              exitScrubMode(rulerEl || btn);
              window.setTimeout(function () {
                suppressNextClick = false;
              }, 0);
            }
          }

          window.addEventListener('pointermove', onMove);
          window.addEventListener('pointerup', onUp);
          window.addEventListener('pointercancel', onUp);
        });
        container.appendChild(btn);
        rulerState.anchorBtns.push(btn);
      })(SECTIONS[i]);
    }
  }

  function updateRulerLabelsLanguage() {
    for (var i = 0; i < rulerState.anchorBtns.length; i++) {
      var sec = SECTIONS[i];
      var btn = rulerState.anchorBtns[i];
      var label = btn.querySelector('.ruler-anchor__label');
      var text = state.lang === 'zh' ? sec.zh : sec.en;
      if (label) {
        label.textContent = text;
      } else {
        btn.textContent = text;
      }
    }
  }

  function getMaxScroll() {
    return Math.max(1, document.documentElement.scrollHeight - window.innerHeight);
  }

  function updateSectionMarks() {
    var maxScroll = getMaxScroll();
    var offset = rulerState.topbarH;
    var track = document.getElementById('ruler-track');
    var trackH = (track && track.clientHeight) || Math.max(240, window.innerHeight - rulerState.topbarH);
    var pad = rulerState.pad;
    var usable = Math.max(1, trackH - 2 * pad);
    var minY = rulerState.topbarH + 20;
    var maxY = window.innerHeight - 20;
    var lastY = minY - 28;

    rulerState.sectionProgs = [];
    for (var i = 0; i < SECTIONS.length; i++) {
      var el = document.getElementById(SECTIONS[i].id);
      var mark = rulerState.sectionMarks[i];
      var btn = rulerState.anchorBtns[i];
      if (!el || !mark) {
        continue;
      }
      var top = el.getBoundingClientRect().top + window.scrollY - offset;
      var prog = Math.max(0, Math.min(1, top / maxScroll));
      rulerState.sectionProgs[i] = prog;
      mark.style.setProperty('--prog', prog.toFixed(6));

      if (btn) {
        var rawY = rulerState.topbarH + pad + prog * usable;
        var y = Math.max(minY, Math.max(lastY + 28, Math.min(maxY, rawY)));
        lastY = y;
        btn.style.setProperty('--scrub-y', y.toFixed(1) + 'px');
      }
    }
  }

  function updateActiveSection() {
    var probe = window.scrollY + rulerState.topbarH + 8;
    var activeIdx = 0;
    for (var i = 0; i < SECTIONS.length; i++) {
      var el = document.getElementById(SECTIONS[i].id);
      if (!el) {
        continue;
      }
      var top = el.getBoundingClientRect().top + window.scrollY;
      if (probe >= top) {
        activeIdx = i;
      }
    }
    state.activeSectionIdx = activeIdx;

    var navLinks = document.querySelectorAll('.nav-link');
    for (var n = 0; n < navLinks.length; n++) {
      var isMatch = navLinks[n].getAttribute('data-section') === SECTIONS[activeIdx].id;
      navLinks[n].classList.toggle('is-active', isMatch);
      if (isMatch) {
        navLinks[n].setAttribute('aria-current', 'location');
      } else {
        navLinks[n].removeAttribute('aria-current');
      }
    }

    for (var b = 0; b < rulerState.anchorBtns.length; b++) {
      var btn = rulerState.anchorBtns[b];
      var isCurrent = b === activeIdx;
      btn.classList.toggle('is-active', isCurrent);
      btn.classList.toggle('is-split-bottom', b === activeIdx + 1);
      if (isCurrent) {
        btn.setAttribute('aria-current', 'location');
      } else {
        btn.removeAttribute('aria-current');
      }
    }
  }

  function getOverviewPxPerPct() {
    var track = document.getElementById('ruler-track');
    var H = (track && track.clientHeight) || Math.max(240, window.innerHeight - rulerState.topbarH);
    return Math.max(2, (H - 2 * rulerState.pad) / 100);
  }

  function stepRulerZoom() {
    rulerState.zoomRaf = 0;
    rulerState.targetPxPerPct = rulerState.isScrubbing
      ? getOverviewPxPerPct()
      : rulerState.normalPxPerPct;
    var diff = rulerState.targetPxPerPct - rulerState.currentPxPerPct;
    if (Math.abs(diff) < 0.08) {
      rulerState.currentPxPerPct = rulerState.targetPxPerPct;
    } else {
      rulerState.currentPxPerPct += diff * 0.42;
      rulerState.zoomRaf = window.requestAnimationFrame(stepRulerZoom);
    }
    updateRuler();
  }

  function enterScrubMode(pointerId, captureTarget) {
    if (!rulerState.isScrubbing) {
      rulerState.isScrubbing = true;
      isDraggingRuler = true;
      document.documentElement.setAttribute('data-ruler-scrub', 'on');
      updateSectionMarks();
    }
    if (pointerId !== undefined && captureTarget && captureTarget.setPointerCapture) {
      rulerState.activePointerId = pointerId;
      try {
        captureTarget.setPointerCapture(pointerId);
      } catch (err) {}
    }
    if (!rulerState.zoomRaf) {
      rulerState.zoomRaf = window.requestAnimationFrame(stepRulerZoom);
    }
  }

  function exitScrubMode(captureTarget) {
    if (!rulerState.isScrubbing && !isDraggingRuler) {
      return;
    }
    rulerState.isScrubbing = false;
    isDraggingRuler = false;
    document.documentElement.removeAttribute('data-ruler-scrub');
    window.clearTimeout(rulerState.scrollIdleTimer);
    document.documentElement.removeAttribute('data-ruler-scrolling');
    if (rulerState.activePointerId !== null && captureTarget && captureTarget.releasePointerCapture) {
      try {
        captureTarget.releasePointerCapture(rulerState.activePointerId);
      } catch (err) {}
    }
    rulerState.activePointerId = null;
    if (!rulerState.zoomRaf) {
      rulerState.zoomRaf = window.requestAnimationFrame(stepRulerZoom);
    }
  }

  function updateRuler() {
    var isDesktop = desktopMQ ? desktopMQ.matches : window.innerWidth >= 1024;
    document.documentElement.setAttribute('data-ruler', isDesktop ? 'on' : 'off');
    if (!isDesktop) {
      updateActiveSection();
      return;
    }

    var track = document.getElementById('ruler-track');
    var tape = document.getElementById('ruler-tape');
    var needle = document.getElementById('ruler-needle');
    var scrubBar = document.getElementById('ruler-scrub-bar');
    var band = document.getElementById('ruler-viewport-band');
    var rulerEl = document.getElementById('scroll-ruler');
    if (!track || !tape || !needle || !band || !rulerEl) {
      updateActiveSection();
      return;
    }

    var H = track.clientHeight || 600;
    var pad = rulerState.pad;
    var usable = Math.max(1, H - 2 * pad);
    var maxScroll = getMaxScroll();
    var progress = Math.max(0, Math.min(1, window.scrollY / maxScroll));
    var pxPerPct = rulerState.currentPxPerPct;
    var needleY = pad + progress * usable;
    var tapeY = needleY - progress * 100 * pxPerPct;

    tape.style.setProperty('--ruler-step', pxPerPct.toFixed(3) + 'px');
    tape.style.height = (100 * pxPerPct + 40).toFixed(1) + 'px';
    tape.style.transform = 'translateY(' + tapeY.toFixed(2) + 'px)';

    if (scrubBar) {
      scrubBar.style.top = needleY.toFixed(2) + 'px';
    }
    needle.style.top = (needleY + (rulerState.isScrubbing ? 2 : 0)).toFixed(2) + 'px';

    var docH = Math.max(window.innerHeight, document.documentElement.scrollHeight);
    var bandH = Math.max(22, Math.min(H * 0.45, (window.innerHeight / docH) * (100 * pxPerPct)));
    var bandTop;
    if (rulerState.isScrubbing) {
      bandTop = pad + (window.scrollY / docH) * (100 * pxPerPct);
    } else {
      bandTop = Math.max(0, Math.min(H - bandH, needleY - bandH * 0.5));
    }
    bandTop = Math.max(0, Math.min(H - bandH, bandTop));
    band.style.top = bandTop.toFixed(1) + 'px';
    band.style.height = bandH.toFixed(1) + 'px';

    var pctInt = Math.round(progress * 100);
    setOdometer(pctInt);
    rulerEl.setAttribute('aria-valuenow', String(pctInt));

    updateActiveSection();
  }

  function scrollFromPointer(clientY) {
    var track = document.getElementById('ruler-track');
    if (!track) {
      return;
    }
    var rect = track.getBoundingClientRect();
    var pad = rulerState.pad;
    var usable = Math.max(1, rect.height - 2 * pad);
    var rel = Math.max(0, Math.min(1, (clientY - rect.top - pad) / usable));
    window.scrollTo({
      top: rel * getMaxScroll(),
      behavior: 'auto'
    });
    updateRuler();
  }

  function bindRulerEvents() {
    var rulerEl = document.getElementById('scroll-ruler');
    if (!rulerEl) {
      return;
    }

    rulerEl.addEventListener('pointerdown', function (e) {
      if (e.button !== 0) {
        return;
      }
      e.preventDefault();
      enterScrubMode(e.pointerId, rulerEl);
      scrollFromPointer(e.clientY);
    });

    rulerEl.addEventListener('pointermove', function (e) {
      if (isDraggingRuler) {
        scrollFromPointer(e.clientY);
      }
    });

    function stopDrag() {
      exitScrubMode(rulerEl);
    }

    rulerEl.addEventListener('pointerup', stopDrag);
    rulerEl.addEventListener('pointercancel', stopDrag);
    window.addEventListener('pointerup', stopDrag);
    window.addEventListener('blur', stopDrag);

    rulerEl.addEventListener('keydown', function (e) {
      var step = 0;
      if (e.key === 'ArrowDown') {
        step = 120;
      } else if (e.key === 'ArrowUp') {
        step = -120;
      } else if (e.key === 'PageDown') {
        step = window.innerHeight * 0.85;
      } else if (e.key === 'PageUp') {
        step = -window.innerHeight * 0.85;
      } else if (e.key === 'Home') {
        window.scrollTo({ top: 0, behavior: 'smooth' });
        e.preventDefault();
        return;
      } else if (e.key === 'End') {
        window.scrollTo({ top: getMaxScroll(), behavior: 'smooth' });
        e.preventDefault();
        return;
      }
      if (step !== 0) {
        e.preventDefault();
        window.scrollBy({ top: step, behavior: 'smooth' });
      }
    });
  }

  function bindMobileNav() {
    var toggle = document.getElementById('nav-toggle');
    var nav = document.getElementById('primary-nav');
    var topbar = document.querySelector('.topbar');
    var topbarInner = document.querySelector('.topbar-inner');
    var topbarLeft = document.querySelector('.topbar-left');
    if (!toggle || !nav) {
      return;
    }

    function syncNavPlacement(isDesktop) {
      if (!topbarInner || !topbarLeft) {
        return;
      }
      if (isDesktop) {
        if (nav.parentElement !== topbarLeft) {
          topbarLeft.appendChild(nav);
        }
      } else if (nav.parentElement !== topbarInner) {
        topbarInner.appendChild(nav);
      }
    }

    function isOpen() {
      return nav.classList.contains('is-open');
    }

    function setOpen(open, options) {
      nav.classList.toggle('is-open', open);
      toggle.setAttribute('aria-expanded', open ? 'true' : 'false');
      syncNavToggleLabel();

      if (open && options && options.focusFirst) {
        var firstLink = nav.querySelector('.nav-link');
        if (firstLink) {
          firstLink.focus();
        }
      } else if (!open && options && options.returnFocus) {
        toggle.focus();
      }
    }

    toggle.addEventListener('click', function () {
      var nextOpen = !isOpen();
      setOpen(nextOpen, { focusFirst: nextOpen });
    });

    var navLinks = nav.querySelectorAll('.nav-link');
    for (var i = 0; i < navLinks.length; i++) {
      navLinks[i].addEventListener('click', function () {
        if (isOpen()) {
          setOpen(false);
        }
      });
    }

    document.addEventListener('keydown', function (ev) {
      if (ev.key === 'Escape' && isOpen()) {
        ev.preventDefault();
        setOpen(false, { returnFocus: true });
      }
    });

    document.addEventListener('click', function (ev) {
      if (isOpen() && topbar && !topbar.contains(ev.target)) {
        setOpen(false);
      }
    });

    var desktopNavMQ = window.matchMedia ? window.matchMedia('(min-width: 821px)') : null;
    if (desktopNavMQ) {
      syncNavPlacement(desktopNavMQ.matches);
      var handleDesktopMatch = function (ev) {
        syncNavPlacement(ev.matches);
        if (ev.matches && isOpen()) {
          setOpen(false);
        }
      };
      if (desktopNavMQ.addEventListener) {
        desktopNavMQ.addEventListener('change', handleDesktopMatch);
      } else if (desktopNavMQ.addListener) {
        desktopNavMQ.addListener(handleDesktopMatch);
      }
    }
  }

  function init() {
    state.lang = getSavedLang();

    stageTablist = initTablist({
      tabs: document.querySelectorAll('.stage-preset-btn[data-stage]'),
      panel: document.getElementById('stage-split'),
      onSelect: function (btn, idx) {
        state.stageManualPaused = true;
        setStagePaused(true, false);
        renderStage(idx, false);
      }
    });

    codeTablist = initTablist({
      tabs: document.querySelectorAll('.code-tab[data-tab]'),
      panel: document.getElementById('code-panel'),
      onSelect: function (btn) {
        renderCodeTab(btn.getAttribute('data-tab'));
        updateSectionMarks();
        updateRuler();
      }
    });

    installTablist = initTablist({
      tabs: document.querySelectorAll('.install-tab[data-install]'),
      panel: document.getElementById('install-panel'),
      onSelect: function (btn) {
        renderInstallTab(btn.getAttribute('data-install'));
      }
    });

    applyTheme(state.theme, false);
    buildOdometer();
    buildRulerTape();
    buildRulerLabels();
    applyLanguage(state.lang, false);
    bindMobileNav();

    var themeBtn = document.getElementById('theme-toggle');
    if (themeBtn) {
      themeBtn.addEventListener('click', function () {
        applyTheme(state.theme === 'dark' ? 'light' : 'dark', true);
      });
    }

    var enBtn = document.getElementById('lang-en');
    var zhBtn = document.getElementById('lang-zh');
    if (enBtn) {
      enBtn.addEventListener('click', function () { applyLanguage('en', true); });
    }
    if (zhBtn) {
      zhBtn.addEventListener('click', function () { applyLanguage('zh', true); });
    }

    /* Interactive Split Live Stage Controls */
    var stageCard = document.getElementById('hero-stage');
    if (stageCard) {
      stageCard.addEventListener('mouseenter', function () {
        state.stageHoverPaused = true;
        syncStagePauseFromSignals();
      });
      stageCard.addEventListener('mouseleave', function () {
        state.stageHoverPaused = false;
        syncStagePauseFromSignals();
      });
      stageCard.addEventListener('focusin', function () {
        state.stageFocusPaused = true;
        syncStagePauseFromSignals();
      });
      stageCard.addEventListener('focusout', function (ev) {
        if (!ev.relatedTarget || !stageCard.contains(ev.relatedTarget)) {
          state.stageFocusPaused = false;
          syncStagePauseFromSignals();
        }
      });
    }

    var stageStatusBtn = document.getElementById('stage-status');
    if (stageStatusBtn) {
      stageStatusBtn.addEventListener('click', function () {
        if (prefersReducedMotion()) {
          syncStagePauseFromSignals();
          return;
        }
        state.stageManualPaused = !state.stageManualPaused;
        if (!state.stageManualPaused) {
          state.stageHoverPaused = false;
          state.stageFocusPaused = false;
        }
        syncStagePauseFromSignals();
        var dict = I18N[state.lang] || I18N.en;
        announceStatus(dict[state.stagePaused ? 'a11y.stagePaused' : 'a11y.stageResumed']);
      });
    }

    var reducedMotionMQ = window.matchMedia ? window.matchMedia('(prefers-reduced-motion: reduce)') : null;
    if (reducedMotionMQ) {
      if (reducedMotionMQ.addEventListener) {
        reducedMotionMQ.addEventListener('change', syncStagePauseFromSignals);
      } else if (reducedMotionMQ.addListener) {
        reducedMotionMQ.addListener(syncStagePauseFromSignals);
      }
    }

    syncStagePauseFromSignals();

    var copyCodeBtn = document.getElementById('copy-code-btn');
    if (copyCodeBtn) {
      copyCodeBtn.addEventListener('click', function () {
        var snippet = CODE_SNIPPETS[state.tab];
        copyWithFeedback(copyCodeBtn, snippet ? snippet.code : '', 'a11y.copiedCode');
      });
    }

    var heroCopyInstallBtn = document.getElementById('hero-copy-install-btn');
    if (heroCopyInstallBtn) {
      heroCopyInstallBtn.addEventListener('click', function () {
        var cmd = document.getElementById('hero-install-cmd');
        copyWithFeedback(heroCopyInstallBtn, cmd ? cmd.textContent.trim() : 'npm install -g wordx', 'a11y.copiedInstall');
      });
    }

    var copyInstallBtn = document.getElementById('copy-install-btn');
    if (copyInstallBtn) {
      copyInstallBtn.addEventListener('click', function () {
        var entry = INSTALL_COMMANDS[state.installTab] || INSTALL_COMMANDS.npm;
        copyWithFeedback(copyInstallBtn, entry.cmd, entry.copiedStatusKey);
      });
    }

    var copyVerifyBtn = document.getElementById('copy-verify-btn');
    if (copyVerifyBtn) {
      copyVerifyBtn.addEventListener('click', function () {
        var cmd = document.getElementById('verify-cmd');
        var text = cmd ? cmd.textContent.trim() : 'wordx doctor';
        copyWithFeedback(copyVerifyBtn, text, 'a11y.copiedVerify');
      });
    }

    var copyMcpBtn = document.getElementById('copy-mcp-btn');
    if (copyMcpBtn) {
      copyMcpBtn.addEventListener('click', function () {
        var cmd = document.getElementById('mcp-cmd');
        var text = cmd ? cmd.textContent.trim() : '';
        copyWithFeedback(copyMcpBtn, text, 'a11y.copiedMcp');
      });
    }

    /* Promo Video Descriptions, Audio Description & Transcript */
    initPromoAccessibility();

    /* Scroll Ruler & Viewport Listeners */
    bindRulerEvents();
    updateSectionMarks();
    updateRuler();

    var rafPending = false;
    function scheduleUpdate() {
      if (rafPending) {
        return;
      }
      rafPending = true;
      window.requestAnimationFrame(function () {
        rafPending = false;
        updateRuler();
      });
    }

    window.addEventListener('scroll', function () {
      if (!rulerState.isScrubbing) {
        document.documentElement.setAttribute('data-ruler-scrolling', 'on');
        window.clearTimeout(rulerState.scrollIdleTimer);
        rulerState.scrollIdleTimer = window.setTimeout(function () {
          document.documentElement.removeAttribute('data-ruler-scrolling');
        }, 650);
      }
      scheduleUpdate();
    }, { passive: true });

    window.addEventListener('resize', function () {
      updateSectionMarks();
      scheduleUpdate();
    }, { passive: true });

    window.addEventListener('load', function () {
      updateSectionMarks();
      scheduleUpdate();
    }, { passive: true });
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init);
  } else {
    init();
  }
})();
