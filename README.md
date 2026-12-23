# fasttext-win (Rust MVP)

参考 AnyTXT Searcher 架构重构的 Windows 本地全文检索工程 MVP，采用 Cargo 多 crate 工作空间组织，兼顾**高性能 `mmap` 索引**、**中文混合分词**、**SQLite WAL 增量元数据**、**NTFS USN Journal 监控（含 `notify` 回退）**、**流式文档解析与 Windows Job Object 进程隔离**以及**三档资源调度**。

## 零本地环境云端出包（GitHub Actions）

无需在本地安装 Rust 或 Visual Studio Build Tools，只需三步即可由云端自动编译出独立的 Windows `fasttext.exe` 与 SHA256 校验文件：

1. **创建仓库**：在 GitHub 新建一个仓库（公开或私有均可，例如 `fasttext-win`）。
2. **上传工程**：将本压缩包解压后的全部文件（务必包含隐藏目录 `.github/workflows/build-windows.yml`）上传或推送到仓库的 `main` / `master` 分支。
3. **下载 `.exe`**：打开仓库的 **Actions** 页面，等待 **Build Windows Executable** 运行完成（也可手动点 `Run workflow` 触发），在运行结果底部的 **Artifacts** 中下载 `fasttext-win-x86_64`，解压即可得到 `fasttext.exe` 与 `fasttext.exe.sha256`（推送 `v*` 标签如 `v0.1.0` 时还会自动附加到 Release）。

## 目录结构

```text
fasttext-win/
├── .github/
│   └── workflows/
│       └── build-windows.yml  # 云端自动构建 Windows .exe 与 SHA256 校验
├── Cargo.toml                 # Workspace 统一依赖与 release 优化配置
├── README.md
└── crates/
    ├── core/                  # Tantivy mmap 索引、CJK+ASCII 分词、SQLite WAL 元数据
    │   └── src/
    │       ├── lib.rs
    │       ├── error.rs
    │       ├── tokenizer.rs   # 中文 unigram+bigram + ASCII 混合分词
    │       ├── metadata.rs    # file_id / volume_serial / last_usn / hash / 状态
    │       └── engine.rs      # SearchEngine（原子提交、按路径增删改查、高亮摘要）
    ├── parser/                # 流式解析与进程隔离 Worker
    │   └── src/
    │       ├── lib.rs
    │       ├── text.rs        # UTF-8 / UTF-16 / GBK 安全读取与字节截断
    │       ├── ooxml.rs       # zip + quick-xml 流式解析 .docx / .xlsx / .pptx
    │       ├── pdf.rs         # PDF 文本抽取接口（PdfExtractor trait）
    │       └── job_object.rs  # Windows Job Object 内存硬上限与超时强杀
    ├── scheduler/             # 三档资源调度器（FullSpeed / SmartYield / LowImpact）
    │   └── src/lib.rs
    ├── watcher/               # NTFS USN Journal 监听 + notify / 目录扫描 fallback
    │   └── src/
    │       ├── lib.rs
    │       ├── usn.rs         # windows-sys 封装与回绕/失效检测
    │       └── fallback.rs    # notify 递归监听与 walkdir 过滤扫描
    └── cli/                   # fasttext 命令行入口
        └── src/main.rs
```

## Windows 快速开始

### 1. 安装 Rust 与构建依赖

在 Windows 终端（PowerShell）中安装：

1. 安装 **Visual Studio Build Tools**（勾选 *Desktop development with C++* / Windows SDK）。
2. 安装 **rustup** 并切换到 MSVC 工具链：

```powershell
winget install Rustlang.Rustup
rustup default stable-x86_64-pc-windows-msvc
rustc --version
cargo --version
```

### 2. 编译与运行单元测试

```powershell
cd fasttext-win
cargo test --workspace
cargo build --release
```

编译完成后，可执行文件位于：

```text
target\release\fasttext.exe
```

### 3. 常用命令

```powershell
# 1) 全量/增量建立索引（支持 full-speed / smart-yield / low-impact）
.\target\release\fasttext.exe --index-dir D:\fasttext_idx index D:\Documents --mode smart-yield

# 2) 毫秒级全文检索（返回路径、相关性得分与高亮摘要）
.\target\release\fasttext.exe --index-dir D:\fasttext_idx search "全文检索" -n 10

# 以 JSON 格式输出（便于后续接 Tauri/egui UI 或脚本）
.\target\release\fasttext.exe --index-dir D:\fasttext_idx search "Rust" --json

# 3) 增量监控目录（--use-usn 会优先探测 NTFS USN Journal，无权限或非 NTFS 时自动回退到 notify）
.\target\release\fasttext.exe --index-dir D:\fasttext_idx watch D:\Documents --use-usn

# 4) 查看索引与 SQLite 元数据统计
.\target\release\fasttext.exe --index-dir D:\fasttext_idx stats
```

## 后续扩展路线

### 1. 接入 `Windows.Media.Ocr`（图片与扫描 PDF OCR）
- 在 `crates/parser` 中新增 `ocr.rs`，使用 `windows` crate 调用 `Windows.Media.Ocr.OcrEngine::TryCreateFromUserProfileLanguages()`。
- 对图片（`.png` / `.jpg` / `.bmp` / `.tif`）和无文本层的扫描 PDF 页面，先在子进程中调用 `job_object::run_sandboxed_command` 执行渲染与 OCR，再将识别文本写入 `IndexDocument.content`。
- 在 `metadata.db` 中利用 `parse_status = 'pending'` 队列异步执行低优先级 OCR，避免阻塞常规文本索引。

### 2. 接入桌面 UI（Tauri / egui）
- **Tauri 方案**：保留 `fasttext-core` 与 `fasttext-scheduler` 作为 Rust 后端，通过 Tauri Command 暴露 `search(query, limit)`、`stats()`、`set_mode(mode)`、`toggle_pause()` 给前端（React/Vue/Svelte），实现系统托盘常驻与全局快捷键唤起。
- **egui 方案**：在同一 Workspace 新增 `crates/gui`，使用 `eframe` 构建单二进制原生客户端，直接调用 `SearchEngine::search` 并渲染 `hit.snippet` 片段。

### 3. PDF 后端增强
- 在 `crates/parser/src/pdf.rs` 中实现 `PdfExtractor` trait（推荐 `pdfium-render` 或调用独立隔离的 `pdftotext` / worker 可执行文件），并通过 `DocumentParser::with_pdf_extractor(...)` 注入。
