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

`ShellTarget` 根據 `Platform::Mac`／`Platform::Linux` 選擇平台實作。檔案操作共用 POSIX 命令；macOS 程序使用 `ps` 的 RSS 與啟動資訊，Linux 使用 `/proc`。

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

## Transport

- `LocalTransport`：Rust 啟動 `/bin/sh -c`；以非阻塞 pipe 收集輸出，限制大小與執行期限。逾時或中斷時停止自行建立的程序群組。
- `SshTransport`：Rust `ssh2`／libssh2。驗證主機 SHA-256 指紋後才做密碼、私鑰或 agent 驗證。CLI 和 PTY 使用不同 channel；保留 stdout、stderr 與退出狀態。
- `SerialTransport`：Rust `serialport`（pty 則以 raw fd 開啟），單一命令佇列。啟用 GUI 模式時同步 shell、實際試用（非僅檢查名稱）以協商編碼（上傳 `base64 -d` 或 `printf` 八進位跳脫；下載 `base64`、`od` 或 `hexdump`）與校驗工具（`cksum`、`sha256sum`、`md5sum`，皆無時改為讀回比對），並使用可寫入的暫存目錄。命令與 stdin 以每行不超過 300 字元、每次往返不超過約 900 bytes 的短框分段上傳、逐段確認，驗證後才執行；輸出寫入暫存檔後分段校驗取回。可寫入檔案，命令長度不受單行限制；逾時依鮑率與資料量計算。

連線設定採欄位白名單寫入，排除密碼、密語與私鑰內容。修改操作在連線內排隊，執行前重新檢查 session generation；重連不會把舊操作送到新 Target。

## 測試

`npm test` 先產生前端資源，再以 `cargo test --workspace` 測試 typed source 路由、真實 macOS CLI 檔案／程序操作、讀寫衝突、憑證設定、Serial framing 與 Rust SSH client。SSH server 僅為測試 fixture，以 Node 啟動，綁定 loopback；不隨桌面 app 發行。

`npm run test:ui` 使用實際 Tauri／WKWebView 和 Rust IPC，在獨立暫存目錄驗證桌面操作。測試入口只編入 debug binary，且需明確設定測試環境；release binary 不包含這個命令。

真實 Embedded Linux、BusyBox 與 Serial 硬體相容性仍需逐台驗證。免 agent 的 Shell 操作不是檔案交易；版本檢查和替換之間，以及 PID 核對和 signal 之間，仍存在競態。
