# Rust Driver、Source 與 Target

核心 crate：`crates/core`（`shell-projection-core`）。核心不依賴 Tauri、Node.js 或桌面 UI；Tauri 只負責 IPC、視窗事件與原生對話框。

## 操作邊界

```text
桌面 UI
  → Tauri request（驗證來源、參數、連線世代）
    ├─ ReadSource.invoke(ReadOperation, input)
    │    → implementation.read[operation].{ target, execute }
    └─ WriteSource.invoke(WriteOperation, input)
         → implementation.write[operation].{ target, execute }
                → Rust target → Local / SSH / Serial transport → Shell
```

`ReadOperation` 與 `WriteOperation` 是不同的 enum；Rust 呼叫端不能將 `WriteOperation::Save` 傳入 `ReadSource::invoke`。`ReadTarget` 和 `WriteTarget` 是獨立 trait，實作可以只提供其中一種。

Implementation 是受信任的程式碼。型別分離限制 API 使用方式，不是隔離任意第三方程式碼的沙箱；read handler 仍應遵守只讀契約。

## 每個操作獨立選擇 Target

`Implementation::posix(read_target, write_target)` 建立預設 bindings；每個 binding 有 `target` 名稱與 `execute` handler。兩個 source 各有自己的 target registry，不必共用執行物件。

```rust
use std::{collections::HashMap, sync::Arc};
use shell_projection_core::operations::*;

fn custom_sources(
    reader: Arc<dyn ReadTarget>,
    writer: Arc<dyn WriteTarget>,
    metrics: Arc<dyn ReadTarget>,
) -> shell_projection_core::Result<(ReadSource, WriteSource)> {
    let mut implementation = Implementation::posix("snapshot", "device");

    // 單獨替換程序查詢的 target。也能提供自訂 execute handler。
    implementation.read.insert(
        ReadOperation::Processes,
        ReadBinding::new("metrics", ReadOperation::Processes),
    );

    let read = ReadSource::new(
        implementation.read,
        HashMap::from([("snapshot".into(), reader), ("metrics".into(), metrics)]),
    )?;
    let write = WriteSource::new(
        implementation.write,
        HashMap::from([("device".into(), writer)]),
    )?;
    Ok((read, write))
}
```

自訂 `execute` handler 是 `Arc<dyn Fn(&dyn ReadTarget, Value) -> Result<ReadOutput> + Send + Sync>`；write handler 使用 `WriteTarget` 並回傳 JSON `Value`。例如同一 operation 可先轉換 input，再呼叫不同 target 方法。

讀快取、寫實際裝置時，版本檢查必須在 write target 對實際內容進行。路徑、內容版本與回傳格式的一致性由 implementation 負責。

## 本機 Mac

```rust
use shell_projection_core::{operations::{ReadOperation, WriteOperation}, target::Driver};
use serde_json::{json, Value};

fn example() -> shell_projection_core::Result<()> {
    let driver = Driver::macos()?;
    let info = driver.read.invoke(ReadOperation::Info, Value::Null)?.json()?;
    let listing = driver.read.invoke(ReadOperation::List, info["home"].clone())?.json()?;
    println!("{listing}");

    // 儲存使用獨立 source；version 來自先前 ReadOperation::Read 的結果。
    // driver.write.invoke(WriteOperation::Save, json!({ path, content, version }))?;
    driver.disconnect();
    Ok(())
}
```

`ShellTarget` 根據 `Platform::Mac`／`Platform::Linux` 選擇程序管理實作；檔案操作共用 POSIX 命令，並依探測結果選擇替代做法（見下方「能力替代」）；macOS 程序使用 `ps` 的 RSS 與啟動資訊，Linux 使用 `/proc`。

新增 HTTP、資料庫或其他 target 只需實作 trait，不需要繼承 Shell adapter。

## 操作契約

| Source / enum | IPC operation | Input | Result |
| --- | --- | --- | --- |
| read `Info` | `system.info` | 無 | HOME、OS、driver、能力等資訊 |
| read `List` | `files.list` | 絕對路徑字串 | `{ path, entries, fetchedAt }` |
| read `Read` | `files.read` | 絕對路徑字串 | `{ path, content, version, bytes }` |
| read `Download` | `files.download` | 絕對路徑字串 | `ReadOutput::Bytes(Vec<u8>)` |
| read `Processes` | `processes.list` | 無 | `{ rows, fetchedAt, memory }` |
| write `Save` | `files.write` | `{ path, content, version }` | 寫入驗證後的檔案內容與版本 |
| write `Mkdir` | `files.mkdir` | 絕對路徑字串 | null；失敗回傳 Err |
| write `Rename` | `files.rename` | `{ from, to }` | null；失敗回傳 Err |
| write `Remove` | `files.remove` | `{ path, directory }` | null；失敗回傳 Err |
| write `Terminate` | `processes.terminate` | `{ pid, startTime }` | null；代表 SIGTERM 已送出 |
| write `Run` | `programs.run` | `{ command, cwd }` | `{ stdout, stderr, code, finishedAt }` |

`entries` 提供 `name`、`path`、`type`、`hidden`。程序 row 提供 `pid`、`ppid`、`name`、`state`、`startTime`，以及 `residentBytes`（macOS）或 `virtualBytes`（Linux）。`startTime` 是 driver 定義的不透明識別字串，UI 只原樣傳回。

檔案 `version` 是原始 bytes 的 SHA-256。文字讀取保留 UTF-8 BOM 與換行；不同的 reader 和 writer 不需要共用記憶體中的檔案版本表。

## 能力替代（Capability substitution）

嵌入式裝置缺少的工具由本專案補上，而不是回報「不支援」。`ShellTarget::probe` 在連線時實際試用工具（不只看 `command -v`），再由 `crates/core/src/capability.rs` 為每個操作選定**一種**策略，存入 `DeviceInfo.strategies`。`system.info`、`capabilities`（`api.rs`）與實際執行（`file_ops.rs`、`substitute.rs`、`target.rs`）讀的是同一份結果，探索與執行不會不一致。

| 策略 | 意義 |
| --- | --- |
| `native` | 使用 Target 本身的工具 |
| `shellFallback` | 以 Target 具備的基本命令組出等效做法 |
| `hostEmulated` | 經基本命令取回資料，由 PC 完成（有位元組上限） |
| `unsupported` | 無法提供；`reason` 說明缺少什麼 |

### 最低需求（primitive floor）

核心只要求：POSIX `sh`（含 `printf` 可輸出 `\000`、`test`／`[`、`cd`、`command -v`、glob、函式與 `$((…))`），`cat`、`ls`（`-lnd`）、`wc`、`mv`、`rm`、`mkdir`。其他工具都是選用並可替代：

| 操作 | native | shellFallback | hostEmulated | 無替代時 |
| --- | --- | --- | --- | --- |
| `files.stat` | `stat -c`（GNU／BusyBox）或 `stat -f`（BSD） | `ls -lnid` + 型別測試 + `date -r`（實測可用時）+ `readlink` + `sha256sum`／`md5sum` | 同左，但檔案雜湊在 PC 端計算 | `ls -lnd` 無法解析 |
| `files.chmod`、`files.install` | `chmod`／`mv` + native stat | `chmod`／`mv` + stat 替代 | 同左 | 缺少 `chmod`／`mv` |
| `files.search`（name） | `find -name` | glob 遞迴走訪 | — | — |
| `files.search`（content） | `find` + `grep -F` | glob 走訪 + `grep -F` | glob 走訪 + `cat`，PC 端字面搜尋 | — |
| `files.chunk` | `dd` | `tail -c +N \| head -c` | — | 缺少 `dd` 與 `tail`／`head` |
| `files.read`、`files.download` | `head -c` | `wc -c` 檢查 + `cat` | — | — |
| `files.write` | `cp -p` 保留屬性 | `chmod` 僅保留權限位元 | — | 缺少 `cp` 且無法 chmod（`files.create`、`files.append` 只需 `cat`／`wc`，不受影響） |
| `files.remove` | `rm`、`rmdir` | — | — | 缺少 `rmdir`（空資料夾刪除需要） |

檔案傳輸另需 `chmod`（目前沒有替代）。新增替代做法 = 在 `RULES` 加一個 candidate 函式、在執行端依 `Resolution::method` 加一個分支，並在 `crates/core/tests/substitution.rs` 的工具組合表加上預期策略。

### 各替代的精度與限制

- **stat 替代**：一次只處理一個路徑；只解析 `ls -lnd[i]` 開頭的欄位（inode、權限、連結數、UID、GID、大小），檔名絕不從 `ls` 輸出取得，因此空白、換行、開頭 `-`、Unicode 都安全。型別由 `[ -L ]`、`[ -d ]`、`[ -f ]` 判斷，不跟隨符號連結。`modified` 只有秒（`date -r`）；無法取得時省略並標示 `precision.modified: "unknown"`。裝置檔不回報大小（`precision.size: "unknown"`）；沒有 `readlink` 時連結目標標示 unknown。輸出包含 `strategy` 與 `precision`。
- **簽章安全**：文字儲存的衝突偵測使用內容 SHA-256（PC 端計算），不依賴任何 Target 工具或 metadata。stat 替代只有秒級時間，因此內容雜湊改為**按需計算**：一般的 `files.stat`（列表、檔案資訊）不讀取檔案內容，一般檔案的簽章只有 metadata（`precision.signature: "metadata"`）；需要強簽章的操作以 `{path, strong: true}` 呼叫，簽章才加入內容雜湊（Target 的 `sha256sum`／`md5sum`，或 PC 端 SHA-256；Local／SSH 上限 1 MiB、Serial 64 KiB），並在可得時附上 `sha256`。符號連結一律加入目標字串雜湊。強簽章的使用者：`files.install` 覆寫檢查、傳輸（`file_jobs.rs`）、歷史還原的前置條件。PC 端雜湊以 `wc -c` 前後大小、`cat` 結束狀態與實際位元組數框住；讀取失敗、長度不符或讀取期間檔案變大，一律降級為 metadata 簽章而非錯誤，絕不把部分內容當成完整簽章。metadata 簽章的限制：`files.install` 拒絕以此覆寫（請改為重新命名或略過）；傳輸則重新讀取來源比對內容；`files.chmod` 接受（只改權限，且仍比對 inode、大小、權限、擁有者、連結數與型別）。原生 `stat` 的簽章本身已足夠嚴格；`strong` 只在有 `sha256sum` 時附上 `sha256`。
- **名稱搜尋替代**：shell 函式遞迴展開 `*`、`.[!.]*`、`..?*`，不進入符號連結資料夾，最深 32 層，最多 2,000 筆（及 1.5 MiB 的路徑輸出），NUL 分隔；任何上限（深度、筆數、位元組）截斷走訪時輸出標記並回報 `truncated: true`；無權讀取的資料夾寫入 `warning`。遞迴不需要 `local`：深度存在函式自己的位置參數中，迴圈清單在進入迴圈前即展開，遞迴返回後不再讀取 `$f`。
- **內容搜尋（PC 端）**：在同一個命令中走訪並以 `cat` 取回一般檔案，每個檔案前後各附 `wc -c` 大小作為框架；大小不符（讀取期間被修改）即停止並標示 `budget.changed`，不會把內容算到別的檔案。預算：Local／SSH 每次 16 MiB、Serial 64 KiB（較慢的連線，於 capability `reason` 說明）；單檔上限 1 MiB；`budget` 輸入只能調低。超過單檔上限（`budget.skippedLarge`）或放不進剩餘預算（`budget.skippedBudget`、`budget.exhausted`）的檔案會被略過，走訪繼續，之後較小的檔案仍會被搜尋；只要有檔案被略過或走訪被截斷，即標示 `truncated: true`。不會取回無上限的目錄樹。
- **chunk 替代**：`tail -c +N` 在部分 BusyBox 版本上會從頭讀取，大型檔案較慢。
- **儲存替代**：沒有 `cp` 時以 `chmod` 套用原檔權限位元；擁有者與時間不保留（`owner-not-preserved`、`times-not-preserved`）。

### BusyBox／GNU 與 macOS（BSD）差異

- `stat`：GNU／BusyBox 使用 `-c`，BSD 使用 `-f`；探測時兩種都實際執行並驗證欄位，GNU 的 `stat -f` 是檔案系統資訊，因此先試 `-c`。BusyBox 可能未編入 `stat` 格式功能，此時改用 `ls` 替代。
- `ls -lnd`：BSD 在權限字串後附加 `@`（延伸屬性）或 `+`（ACL），解析只取前 10 個字元；BSD 的裝置檔顯示 `0x…`，BusyBox／GNU 顯示 `major, minor`，兩者都視為大小未知。
- `date -r FILE`：GNU、BusyBox 與新版 macOS 支援；舊版 BSD 的 `-r` 代表秒數，因此以實際輸出是否為數字判斷（`0` 也有效：initramfs 或沒有時鐘的裝置上 `/` 的 mtime 可能是 0），不只看工具存在。GNU／BusyBox 的 `date -r` 會跟隨符號連結，故連結的 mtime 一律為 unknown。
- `wc -c` 在 BSD 會補空白；腳本以 `$((n+0))` 正規化。
- 測試：`crates/core/tests/substitution.rs` 以本機 shell 搭配只含特定工具符號連結的 PATH 模擬 Full、OpenWrt、Minimal 與 Floor 工具組合，同一套契約在每種組合執行並檢查回報的策略。在 macOS 上執行時 `ls`／`date`／`stat` 是 BSD 版本；真實 OpenWrt（BusyBox）則以 QEMU 驗證。

## Transport

- `LocalTransport`：Rust 啟動 `/bin/sh -c`；以非阻塞 pipe 收集輸出，限制大小與執行期限。逾時或中斷時停止自行建立的程序群組。
- `SshTransport`：Rust `ssh2`／libssh2。驗證主機 SHA-256 指紋後才做密碼、私鑰或 agent 驗證。CLI 和 PTY 使用不同 channel；保留 stdout、stderr 與退出狀態。
- `SerialTransport`：Rust `serialport`（pty 則以 raw fd 開啟），單一命令佇列。啟用 GUI 模式時同步 shell、實際試用（非僅檢查名稱）以協商編碼（上傳 `base64 -d` 或 `printf` 八進位跳脫；下載 `base64`、`od` 或 `hexdump`）與校驗工具（`cksum`、`sha256sum`、`md5sum`，皆無時改為讀回比對），並使用可寫入的暫存目錄。命令與 stdin 以每行不超過 300 字元、每次往返不超過約 900 bytes 的短框分段上傳、逐段確認，驗證後才執行；輸出寫入暫存檔後分段校驗取回。可寫入檔案，命令長度不受單行限制；逾時依鮑率與資料量計算。

連線設定採欄位白名單寫入，排除密碼、密語與私鑰內容。修改操作在連線內排隊，執行前重新檢查 session generation；重連不會把舊操作送到新 Target。

## 測試

`npm test` 先產生前端資源，再以 `cargo test --workspace` 測試 typed source 路由、真實 macOS CLI 檔案／程序操作、讀寫衝突、憑證設定、Serial framing 與 Rust SSH client。SSH server 僅為測試 fixture，以 Node 啟動，綁定 loopback；不隨桌面 app 發行。

`npm run test:ui` 使用實際 Tauri／WKWebView 和 Rust IPC，在獨立暫存目錄驗證桌面操作。測試入口只編入 debug binary，且需明確設定測試環境；release binary 不包含這個命令。

真實 Embedded Linux、BusyBox 與 Serial 硬體相容性仍需逐台驗證。免 agent 的 Shell 操作不是檔案交易；版本檢查和替換之間，以及 PID 核對和 signal 之間，仍存在競態。
