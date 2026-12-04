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
| `files.write` | `cp -p` 保留屬性 | `chmod` 僅保留權限位元 | — | 缺少 `cp` 且無法 chmod；或儲存本身需要的 `cat`、`wc`、`mv`、`rm` 缺任一項、或 `files.read` 不可用（探測與儲存使用同一組條件，不會宣告可用卻在儲存時被拒絕；`files.create`、`files.append` 不受 `cp`／`chmod` 影響） |
| `files.create` | `cat` 寫入私有暫存檔，`ln` 發布後 `rm` 暫存名稱；沒有硬連結時 `mv` | — | — | `cat`、`mv`、`rm` 缺任一項或 `files.read` 不可用（`ln` 可缺；硬連結在執行時也可能失敗，例如 FAT，所以 `mv` 不可缺。建立時以同一組條件檢查） |
| `files.remove` | `rm`、`rmdir` | — | — | 缺少 `rmdir`（空資料夾刪除需要） |

檔案傳輸另需 `chmod`（目前沒有替代）。新增替代做法 = 在 `RULES` 加一個 candidate 函式、在執行端依 `Resolution::method` 加一個分支，並在 `crates/core/tests/substitution.rs` 的工具組合表加上預期策略。

### 各替代的精度與限制

- **stat 替代**：一次只處理一個路徑；只解析 `ls -lnd[i]` 開頭的欄位（inode、權限、連結數、UID、GID、大小），檔名絕不從 `ls` 輸出取得，因此空白、換行、開頭 `-`、Unicode 都安全。型別由 `[ -L ]`、`[ -d ]`、`[ -f ]` 判斷，不跟隨符號連結。`modified` 只有秒（`date -r`）；無法取得時省略並標示 `precision.modified: "unknown"`。裝置檔不回報大小（`precision.size: "unknown"`）；沒有 `readlink` 時連結目標標示 unknown。輸出包含 `strategy` 與 `precision`。
- **簽章安全**：文字儲存的衝突偵測使用內容 SHA-256（PC 端計算），不依賴任何 Target 工具或 metadata。儲存的發布命令在 `mv` 之前由裝置重新比對內容，上傳新內容期間的修改不會被覆寫：有 `sha256sum` 時比對版本；只有 `md5sum` 時比對所讀內容的 MD5；兩者皆無時，讀取版本前先在裝置上把檔案複製成私有暫存檔（`.shell-projection-<id>`，讀取的正是這份副本），發布前比對內容（有 `cmp` 時用 `cmp -s`，否則比對大小與文字：以 shell 字串比較，可儲存的檔案不含 NUL），結束時刪除。這份副本本身受限：`head -c` 最多複製 1 MiB + 1 byte、沒有 `head -c` 時 `dd` 最多 1 MiB + 1 KiB、兩者皆無時在 `ulimit -f 2049` 下 `cat`（依 shell 以 512 或 1024 byte 為單位，最多 2 MiB + 1 KiB），超過 1 MiB 即拒絕，讀取後才變大的檔案不會填滿裝置的檔案系統；`ulimit -f` 也不可用時拒絕儲存。每次讀取的結束狀態都會檢查：讀取失敗回報「無法讀取檔案以確認內容未變更」，不會當成內容已被修改。新檔案在內容寫入且長度確認之後才套用原檔的權限（`cp -p` 先保留擁有者與群組，再暫時加上擁有者寫入權），所以唯讀檔案（0444）也能儲存，寫入也不會清掉 setuid／setgid；setuid／setgid 只在新檔案的擁有者／群組（`ls -lnd`）與原檔相同時保留（例如沒有 `cp` 的 root 儲存他人的檔案時不保留）。不以 metadata 代替：原地修改可保持大小、inode 與秒數。stat 替代只有秒級時間，因此內容雜湊改為**按需計算**：一般的 `files.stat`（列表、檔案資訊）不讀取檔案內容，一般檔案的簽章只有 metadata（`precision.signature: "metadata"`）；需要強簽章的操作以 `{path, strong: true}` 呼叫，簽章才加入內容雜湊（Target 的 `sha256sum`／`md5sum`，或 PC 端 SHA-256；Local／SSH 上限 1 MiB、Serial 64 KiB），並在可得時附上 `sha256`。符號連結一律加入目標字串雜湊。強簽章的使用者：`files.install` 覆寫檢查、傳輸（`file_jobs.rs`）、歷史還原的前置條件。PC 端雜湊以 `wc -c` 前後大小、`cat` 結束狀態與實際位元組數框住；讀取失敗、長度不符或讀取期間檔案變大，一律降級為 metadata 簽章而非錯誤，絕不把部分內容當成完整簽章。metadata 簽章的限制：`files.install` 拒絕以此覆寫（請改為重新命名或略過）；傳輸則重新讀取來源比對內容；`files.chmod` 接受（只改權限，且仍比對 inode、大小、權限、擁有者、連結數與型別；型別與簽章在執行 `chmod` 的同一個命令中重新檢查，被換成符號連結的項目會被拒絕而不是跟隨）。原生 `stat` 的簽章本身已足夠嚴格；`strong` 只在有 `sha256sum` 時附上 `sha256`。
- **名稱搜尋替代**：shell 函式遞迴展開 `*`、`.[!.]*`、`..?*`，不進入符號連結資料夾，最深 32 層，最多 2,000 筆（及 1.5 MiB 的路徑輸出），NUL 分隔；任何上限（深度、筆數、位元組）截斷走訪時輸出標記並回報 `truncated: true`；無權讀取的資料夾寫入 `warning`。遞迴不需要 `local`：深度存在函式自己的位置參數中，迴圈清單在進入迴圈前即展開，遞迴返回後不再讀取 `$f`。
- **內容搜尋（PC 端）**：在同一個命令中走訪並以 `cat` 取回一般檔案，每個檔案前後各附 `wc -c` 大小作為框架；大小不符（讀取期間被修改）即停止並標示 `budget.changed`，不會把內容算到別的檔案。預算：Local／SSH 每次 16 MiB、Serial 64 KiB（較慢的連線，於 capability `reason` 說明）；單檔上限 1 MiB；`budget` 輸入只能調低。無法讀取的檔案（`budget.skippedUnreadable`，並在 `warning` 以 `permission denied: ./名稱` 列出）、超過單檔上限（`budget.skippedLarge`）或放不進剩餘預算（`budget.skippedBudget`、`budget.exhausted`）的檔案會被略過，走訪繼續，之後較小的檔案仍會被搜尋；只要有檔案被略過或走訪被截斷，即標示 `truncated: true`。不會取回無上限的目錄樹。
- **chunk 替代**：`tail -c +N` 在部分 BusyBox 版本上會從頭讀取，大型檔案較慢。
- **儲存替代**：沒有 `cp` 時以 `chmod` 套用原檔權限位元；擁有者與時間不保留（`owner-not-preserved`、`times-not-preserved`）。
- **傳輸**：複本取得來源的權限（三位或四位八進位），檔案與資料夾皆同；擁有者、時間與 ACL 不保留。複本屬於登入使用者，因此 setuid 只在複本擁有者（uid）與來源相同時保留，檔案的 setgid 只在複本群組（gid）與來源相同時保留，否則略去並列入工作的 `warnings`（uid／gid 取自各 stat 策略：原生 `stat` 的 `%u %g`、`ls -lnd` 的數字欄）；資料夾的 setgid 與 sticky 一律保留。`chmod` 後比對裝置回報的權限與預期值：不同時複製只發出警告，剪下則保留來源（`CONFLICT`；重試會完成移除，不再比對權限）。「重新命名」不會動到既有的目的項目，因此只比對目的資料夾與來源（目的項目是指向來源的符號連結時不拒絕；貼到來源自己的資料夾會產生改名的複本）。既有的目的項目若是本批已安裝的複本（不分大小寫的檔案系統上的另一種拼法，或經由連結），除「重新命名」外一律停止並回報 `INVALID_REQUEST`：先前的項目維持完成，後面的項目回報為拒絕而非略過。跨 session 的剪下（兩個 profile 可能連到同一台裝置，無法在裝置上比對兩邊的路徑）在刪除來源前先把來源改名為同資料夾內的 `.shell-projection-cut-<id>`，再確認複本仍存在、資料夾時在改名後的來源內建立的空資料夾不會出現在複本內、且每個項目都與複本相符，才刪除改名後的來源；否則改回原名並以 `CONFLICT` 結束。過程中來源不在原路徑；改回失敗（例如連線中斷）時錯誤訊息列出暫用名稱。複本內部之後才建立、指向來源一部分的掛載點無法偵測。開始前先決定每個來源的目的名稱：兩個來源同名（或與待完成剪下的複本同名）時，除「重新命名」外整批拒絕；覆寫前也確認目的項目不是本批（或先前工作）安裝的複本，即使名稱拼法不同（不分大小寫的檔案系統）或經由符號連結。同一裝置上，以 `test -ef`（裝置與 inode）並從目的資料夾以 `cd -P ..` 逐層往上比對，確認目的資料夾不是來源本身或其中的資料夾，目的項目也不是來源本身；經符號連結（`/view` → `/disk`）的路徑同樣會被拒絕。此檢查在複製前、剪下刪除來源前、以及重試完成剪下前各做一次；shell 不支援 `-ef` 或 `cd -P` 時，同裝置傳輸以錯誤結束，不會略過檢查。傳輸資料夾時，另以 `test -ef` 比對目的資料夾與列舉來源時遇到的每個資料夾：來源中的資料夾掛載到別處（`mount --bind /data/tree/sub /view`）時，從 `/view` 以 `cd -P ..` 往上會離開來源樹，這項比對仍會拒絕把樹貼進自己（測試以命令改寫模擬掛載；未在真正的 bind mount 上驗證）。
- **歷史還原的上層目錄檢查**：快照還原寫入路徑時，`files.create`、`files.write`、`files.append`、`files.install`、`files.chmod`、`files.remove` 會收到內部欄位 `parents`（路徑上方每一層目錄應有的型別：`directory`，或快照記錄的 `link`（含可讀到的目標）、`file`、`special`），在寫入的同一個命令開頭以 `[ -d ]`、`[ ! -L ]`、`[ -L ]` 與 `readlink` 重新檢查，任一層不符就回報 `CONFLICT`、不寫入任何東西（含旁邊的暫存檔、無雜湊工具時儲存前的裝置端副本與其刪除）。只用 shell 內建測試與 `readlink`，沒有 `stat` 的 BusyBox 也適用；需要比對連結目標而裝置沒有 `readlink` 時拒絕寫入。此欄位不在公開的操作 schema 中，但任何呼叫端（包括 MCP 的 `device_write`）都能傳入；它只增加條件，不取代各操作原有的前置條件，名稱須是寫入路徑上方的目錄，否則回報 `INVALID_REQUEST`。檢查與寫入在同一個 shell 命令中但不是原子操作：兩者之間被換成符號連結的目錄不會被發現。

### BusyBox／GNU 與 macOS（BSD）差異

- `stat`：GNU／BusyBox 使用 `-c`，BSD 使用 `-f`；探測時兩種都實際執行並驗證欄位，GNU 的 `stat -f` 是檔案系統資訊，因此先試 `-c`。BusyBox 可能未編入 `stat` 格式功能，此時改用 `ls` 替代。
- `ls -lnd`：BSD 在權限字串後附加 `@`（延伸屬性）或 `+`（ACL），解析只取前 10 個字元；BSD 的裝置檔顯示 `0x…`，BusyBox／GNU 顯示 `major, minor`，兩者都視為大小未知。
- `date -r FILE`：GNU、BusyBox 與新版 macOS 支援；舊版 BSD 的 `-r` 代表秒數，因此以實際輸出是否為數字判斷（`0` 也有效：initramfs 或沒有時鐘的裝置上 `/` 的 mtime 可能是 0），不只看工具存在。GNU／BusyBox 的 `date -r` 會跟隨符號連結，故連結的 mtime 一律為 unknown。
- `wc -c` 在 BSD 會補空白；腳本以 `$((n+0))` 正規化。
- 測試：`crates/core/tests/substitution.rs` 以本機 shell 搭配只含特定工具符號連結的 PATH 模擬 Full、OpenWrt、Minimal 與 Floor 工具組合，同一套契約在每種組合執行並檢查回報的策略。在 macOS 上執行時 `ls`／`date`／`stat` 是 BSD 版本；真實 OpenWrt（BusyBox）則以 QEMU 驗證。

## Transport

- `LocalTransport`：Rust 啟動 `/bin/sh -c`；以非阻塞 pipe 收集輸出，限制大小與執行期限。逾時或中斷時停止自行建立的程序群組。
- `SshTransport`：Rust `ssh2`／libssh2。驗證主機 SHA-256 指紋後才做密碼、私鑰或 agent 驗證。CLI 和 PTY 使用不同 channel；保留 stdout、stderr 與退出狀態。
- `SerialTransport`：Rust `serialport`（pty 則以 raw fd 開啟），單一命令佇列。啟用 GUI 模式時同步 shell、實際試用（非僅檢查名稱）以協商編碼（上傳 `base64 -d` 或 `printf` 八進位跳脫；下載 `base64`、`od` 或 `hexdump`）與校驗工具（`cksum`、`sha256sum`、`md5sum`，皆無時改為讀回比對，並確認檔案在預期長度處結束，較長的檔案不算相符），並使用可寫入的暫存目錄。命令與 stdin 以每行不超過 300 字元、每次往返不超過約 900 bytes 的短框分段上傳、逐段確認，驗證後才執行；輸出寫入暫存檔後分段校驗取回；沒有 `dd` 且只能以 `base64` 下載時無法分段，整個檔案在單一回覆框內取回（上限 512 KiB），仍以校驗或兩次相同讀取驗證。可寫入檔案，命令長度不受單行限制；逾時依鮑率與資料量計算。分段上傳的檔案最後在 Target 上逐段接合，所需時間隨段數與 Target 的儲存裝置而定（慢的 flash 可能遠超過延遲容許值），且重送時從頭重建，重試等不到慢的 Target；因此接合每接好一段就印出一個進度位元組（ACK，0x06），PC 依進度計時，如 XMODEM、Kermit 等序列傳輸協定逐封包計時而非計算整段傳輸：PC 知道段數，最多只採計與段數相同的進度位元組；每採計一個，就從它到達時起給下一段一個回覆容許時間（延遲容許值加上回覆的傳輸時間）；最後一段的進度之後，再給該容許時間加上接合至今已用的時間（最後一段之後只剩對接合結果計算校驗，讀取的正是先前各段寫入的資料）。超過段數的進度位元組（例如接合迴圈被線路雜訊損壞而不會結束，或雜訊本身）不再延長等待，因此總等待時間有上限，逾時後照常重新同步（Ctrl-C 會停止迴圈）並重送。遺失的接合請求沒有進度，照常在延遲容許值後逾時、重新同步並重送；接合進行中停止進度（例如 Target 當機）時，在最後一個進度之後一個容許時間內逾時（最後一段之後則再加上已用時間）。

### Serial 細節

- **獨占開啟**：開啟前先在使用者的 runtime／暫存目錄（`$XDG_RUNTIME_DIR` 或 `$TMPDIR` 下的 `shell-projection-<uid>/`，0700）取得以裝置正規路徑命名的鎖檔 `flock`（macOS 的 `/dev/cu.X` 與 `/dev/tty.X` 共用同一把），再對裝置描述元本身 `flock(LOCK_EX|LOCK_NB)`；實體埠另有 `serialport` 設定的 TIOCEXCL。macOS 上 TIOCEXCL 擋不住同一使用者再次開啟 pty，但 pty slave 的 `flock` 有效。第二個開啟者（同程序或其他程序，例如桌面與 MCP）立即失敗：「Serial 連接埠正由另一個 Shell Projection 程序使用（PID n）」。中斷連線時立即關閉描述元；drop 與程序結束（含 SIGKILL）也會由核心釋放鎖。不使用 `flock` 的其他程式（如 `screen`）不受此限制。
- **暫存目錄**：`<候選目錄>/.shell-projection-serial-<session>`，內含擁有者標記 `o`（shell PID 與 Linux boot id）。接管時只清除可證明已失效的其他 session 目錄：不同 boot、同一個 shell 的舊 session、或擁有者 PID 已不存在（Linux 用 `/proc/<pid>`，否則 `kill -0`）；只刪除名稱完全符合產生格式（前綴加八個小寫字母、不是符號連結）、有數字擁有者標記、且內容只有暫存檔名之一般檔案的目錄；沒有標記或名稱只是相近的目錄（例如使用者自己的 `.shell-projection-serial-notes`）不論多舊都不刪除；目前的目錄永不刪除。PID 重用只會讓失效目錄被保留（安全方向）。每次接管都產生新的 session 名稱，且只使用自己剛建立的目錄：名稱已存在的目錄（即使是同一連線先前 session 用過的名稱）不會被沿用，除非它不是符號連結、且擁有者標記正是目前的 shell（回覆遺失後重送建立請求的情況），否則改試下一個候選目錄。同樣的規則也用於目前的目錄：回到主控台、結果未知而結束 session（見下）時，只刪除名稱符合暫存格式的一般檔案，再以 `rmdir` 移除目錄；目錄內若有其他東西（使用者的檔案、子目錄、符號連結），這些東西與目錄本身都保留。上一個命令的檔案（在下一個命令執行前刪除）與暫存空間不足時的清理也用同一個完全符合的規則，只刪除暫存檔名的一般檔案：例如 `12.notes`、`12.notes.s`、`g.1x` 都不是暫存檔名，不會刪除。這些清理共用同一條名稱規則；空間不足時無法再暫存任何東西，該清理是直接輸入的命令，所以規則本身不含引號與 `[!`（逐字元檢查數字部分），檔名只出現在變數指定與 `case` 中，不會被斷詞或展開萬用字元：含空白、萬用字元或開頭為 `-` 的檔名一律不符合，只有通過規則的名稱（只有數字、`.` 與小寫字母）才交給 `rm`。空間不足時的清理保留 session 標記（`o`、`y`、`h`、`q`）。
- **執行**：腳本的 stdout 與 stderr 直接重導到兩個暫存檔（不經管線），shell 只等待腳本本身；背景子程序（如 `sleep 30 &`、daemon）繼承這些檔案也不會延遲結束狀態。腳本結束時各取最多 `max_bytes + 1` bytes 的快照；`max_bytes` 限制 stdout 與 stderr 的**合計**（與 Local／SSH 相同），超過時回報「Serial 命令輸出超過限制」。stderr 為空時不需額外往返（狀態回覆含兩個串流的長度；沒有 `wc` 時至少回報是否為空）。兩個串流各自完整，但彼此間的輸出先後順序不保留。逾時時送出 Ctrl-C，執行中的子 shell 一併結束，回報「Serial 命令逾時，已中斷命令」。
- **失敗分級**：(1) *軟性失敗*：重試用盡但 shell 仍回應重新同步時，只讓該操作失敗、維持連線與 GUI 模式，並說明命令是否執行過（「操作未完成也未執行命令」可直接重試；「命令結果未知」需先查證；「命令已執行，但輸出未能完整取回」）。損壞的回覆框（框界錯誤或無法解析）會立即重送，不必等逾時；損壞與逾時分開計算次數。每個 staged 命令仍以 high-water mark 保證最多執行一次：命令編號先寫入暫存檔、再改名覆蓋 `h` 並讀回確認，確認成功才執行；寫入失敗（例如空間不足）時舊的 `h` 不會被截斷，命令不執行，回報「無法寫入執行編號，命令未執行」或空間不足訊息。回覆框的種類字元沒有校驗，線路雜訊可能把「已開始」（`B`）變成「無法寫入執行編號」（`Z`）；因此 `Z` 只在隨後的狀態回覆（有校驗工具時校驗，否則須連續兩次相同）確認「未開始」且 `h` 低於本次編號時才如此回報，狀態顯示命令已執行時照常取回結果。失敗後會把該命令編號封存，遲到的副本不會執行。`h` 在接管時建立為 0，之後只會增加；狀態查詢回報「未開始」時一併回報 `h` 的值，只有 `h` 仍可讀取、不低於 PC 已知的值、且小於本次命令編號，並且沒有收到過開始確認時，才判定命令未開始而重送。若開始標記、狀態檔與 `h` 在 Target 上遺失（例如 Target 上的清理程式刪除了暫存檔，而暫存目錄與 shell 仍在），就無法分辨「未開始」與「已執行但紀錄被刪」：回報「Serial 命令的執行紀錄在 Target 上遺失，結果未知，未重新執行；已返回主控台模式，請先查證再重試」，命令不會重送，該 GUI session 結束（盡力還原 tty、刪除暫存檔，離開 GUI 模式，連線保持；再次啟用 GUI 模式會建立新的 session）。沒有校驗工具時，嵌入執行請求的腳本與輸入在執行前檢查其長度（有 `wc` 時須完全相符，否則至少不是空檔）；沒有 `cat` 時腳本不嵌入，而是像長腳本一樣分段上傳（以 `dd` 組合），不會把沒寫入的空腳本當成已執行。取回輸出時，每個回覆框附帶 Target 端讀取（`dd` 與編碼器）的結束狀態，讀取失敗算作讀取失敗並重試，不會被當成檔案結尾；沒有 `wc` 時，狀態回報非空的串流取回空內容也視為不完整。命令已結束但輸出擷取檔已不存在或無法讀取時（例如被 Target 上的清理程式刪除，而完成紀錄仍在），狀態回報該串流遺失（不論有沒有 `wc`），回報「命令已執行，但輸出未能完整取回」，不會當成空的輸出。沒有 `dd` 時，`od -j`／`hexdump -s` 跳到檔案結尾後失敗且沒有內容，仍視為檔案結尾（這些工具在結尾處的行為不一致）。(2) *回到主控台*：每次重新同步都核對 session 標記（`$_spd`；探測回覆中標記送兩次，兩份不同即視為雜訊損壞，且須連續兩次得到同一個不同標記才判定）；標記消失或改變表示 shell 已登出或被取代；若期間出現開機訊息或登入提示（`[    0.000000]`、`Linux version`、`Please press Enter to activate this console`、`login:`、`Password:` 等），則判定為重新開機。兩者都離開 GUI 模式、發出通知並恢復主控台串流，連線保持。一旦看到 bootloader 或 kernel 輸出（`U-Boot`、`Booting Linux`、`Linux version`、`[    0.000000]`、`reboot: Restarting system`），transport 不再送出任何輸入（同步探測、逾時中斷用的 Ctrl-C 都不送），直接回到主控台：開機期間的輸入可能中斷 autoboot，或落入早期開機提示（OpenWrt QEMU 實測：開機中送入的輸入會讓 console 停在「Please press Enter to activate this console」後再也沒有 shell）。接管（`gui_mode(true)`）前也會先觀察約 100 ms 的輸出，若仍是開機訊息則回報「Target 正在開機」，不送任何輸入；這 100 ms 內出現兩行以上開機後 30 秒內的 kernel 時間戳（`[    5.123456] ...`）也視為開機中。此外也檢查主控台模式下先前收到的輸出（最近 8–16 KiB，回到主控台後因重新開機而離開 GUI 模式時，觸發的開機訊息也保留）：若其中最後一則 bootloader／kernel 開機訊息（上列訊息，加上 `Hit any key to stop autoboot`、`Press any key to stop autoboot`、OpenWrt 的 `to enter failsafe mode`；沒有這些時，則為兩行以上早期 kernel 時間戳中的第一行）之後，既沒有登入提示（`login: `、`Password: `、`Please press Enter to activate this console`），也沒有以 shell 提示字元開頭的一行（一個不含空白、至多 64 字元、含英數字或 `/`、`~` 的詞，接著 `# `、`$ ` 或 `% `，例如 `root@OpenWrt:~# `、`/ # `；顏色控制碼不影響），就視為開機尚未完成，同樣回報「Target 正在開機」且不送任何輸入。例如 bootloader 印出倒數後靜默等待按鍵，接管不會送出 Enter。剩餘限制：只能依據 transport 實際看到的輸出判斷。連線建立前就開始的靜默等待（沒看到開機訊息）、已捲出保留範圍的開機訊息、開機中沒有任何輸出的長時間靜默，都無法分辨；開機後的提示字元若不符上述格式（例如含空白的 `[root@host ~]# `、以 `> ` 結尾）且之前沒有登入提示，接管會一直回報開機中，直到 shell 印出可辨識的提示字元，或中斷後重新連線（重新連線時保留的輸出清空）。每個請求開始前也會先讀取已到達的輸出，若其中已有上述重新開機訊息（或兩行以上早期 kernel 時間戳），同樣不送任何輸入、直接回到主控台；一行分段寫出時（見下），每一段寫出前都再讀取並檢查一次，開機訊息在兩段之間出現時，其餘各段不再送出。(3) *中斷連線*：連結本身失敗，或重新同步失敗且沒有開機／登入跡象（「Serial 傳輸重試次數已用盡：Target shell 對中斷與同步探測都沒有回應（可能有程式正在讀取主控台輸入），已關閉連線」）。重新同步依序送出 Ctrl-U、Ctrl-C 與關閉未完成結構的行（`:`、`)`、`fi`），每次之後送一個探測；都沒有回應時，可能有忽略 Ctrl-C 的程式正在讀取 console：線路雜訊可能把直接輸入的一行改成另一個命令（例如 `dd` 翻轉一個 bit 成為行編輯器 `ed`，它忽略 Ctrl-C，輸出又被該行導向暫存檔，所以什麼都不印）。此時與 `expect` 類自動化相同（Ctrl-C，然後 EOF，最後放棄並回報），在空行上送出 EOF（Ctrl-U 後 Ctrl-D），最多兩次（`ed` 的緩衝區被修改過時要第二次），每次之後探測；仍無回應才放棄。EOF 只在 session shell 忽略 EOF 時送出：接管時的設定在 `set +o` 列出 `ignoreeof` 的 shell（bash、dash 等 POSIX shell）執行 `set -o ignoreeof`（並記住是否由本 session 開啟，回到主控台時關回），確認已開啟才回報 PC；這時提示字元前的 EOF 不會登出 shell，有 `stty` 時 `eof` 鍵也因此保留（否則照舊 `stty eof undef`）。不支援 `ignoreeof` 的 shell 不送 EOF（在提示字元前會登出 shell），行為同前。`quit`（Ctrl-\）不用：有 `stty` 時接管已停用它，而會忽略 Ctrl-C 的讀取程式通常也忽略 SIGQUIT（macOS 的 `ed` 實測如此）；Ctrl-Z 也不用：沒有 job control 的 shell 會一直等待被停止的程式。全螢幕（raw mode）程式不處理 EOF，仍會放棄並關閉連線；重新連線後在主控台中結束該程式，有 `stty` 時再以 `stty sane` 恢復回顯。
- **Target 不讀取輸入**：送進沒人讀的 console 的輸入不會消失，而是等著被下一個讀 console 的程式收到（bootloader、早期開機）。因此：(a) target 超過 0.5 秒沒有任何輸出後，新的一行只在 target 回應 1 byte 的 ping（Enter）後才送出（最多 ping 兩次）。接管時記下 shell 對 Enter 的回應結尾（提示字元，例如 `:~# `），之後只有含它或以續行提示 `> ` 結尾的回應才算數，其間的 kernel 訊息（例如關機時）不算。接管時在送出任何探測前也先 ping（此時還不知道提示字元，任何回應都算）。重新同步的探測不 ping：讀取 console 的程式在 Ctrl-C 之前可能什麼都不回應。echo 關閉且提示字元為空的 shell 不回應 Enter，這種 session 不 ping（沒有這層保護）。(b) 輸入分段寫出（16 bytes 起，倍增到 128），每段之後以 `TIOCOUTQ` 確認 target 已取走；2.5 秒毫無進展（QEMU 在 pty 重新開啟後約 1 秒才開始讀）就以 `tcflush` 丟棄尚未送達的部分。(a) 或 (b) 失敗時回報「Target 沒有讀取 Serial 輸入（可能正在關機或重新開機）……」，回到主控台模式，之後 10 秒內、或在 target 印出任何東西之前，不再送出任何輸入。
- **QEMU 重新開機的限制**（OpenWrt 25.12.6 armsr、QEMU 11.1.4 `-accel hvf`、PL011 接 host pty 實測）：`reboot` 立即返回，舊 shell 再活幾秒，console 靜默約 4 秒後才出現 `reboot: Restarting system`。guest 關閉 console 之後只再收 2 bytes；若有更多輸入在等，QEMU 從此不再把 console 輸入交給這個 guest：重新開機後、`tcflush` 丟棄等待中的輸入後、重新開啟 pty 後都一樣，只有重啟 QEMU 才恢復（1 byte 則無影響）。上面的保護涵蓋在 shell 消失**之後**才開始的請求；shell 被終止時**正在進行**的請求，已寫出的那一段（最多 128 bytes）仍會送達；開機訊息出現之前（OpenWrt 在 `reboot` 後靜默約 4 秒），這一行其餘各段與隨後重新同步送出的 Ctrl-C／探測行也仍會送出，console 輸入就此失去。所以 `reboot` 之後，client 應先等 target 重新開機完成（約 10 秒以上；`npm run test:serial-qemu` 的「reconnect after reboot」等 12 秒）再送請求，然後重複 `session_connect` 直到新開機的 shell 重新進入 GUI 模式。實體 UART 的重新開機行為尚未驗證：不一定有這個 QEMU 問題，但開機中送入的輸入仍可能中斷 autoboot。另外，上述 `TIOCOUTQ` 檢查量測的是 host 的傳送佇列，不是 target 實際讀取的位元組；已經在傳輸途中的框，在開機輸出開始後仍可能到達 target。
- **工具旗標**：輸出擷取用的 `head -c` 與編碼、校驗工具一樣以實際執行測試（`printf ABC|head -c 2` 須得到 `AB`），不是只看 `head` 是否存在；不支援 `-c` 的 `head`（部分 BusyBox）改用 `dd`，沒有 `dd` 時用 `cat`。
- **暫存空間不足**：暫存檔寫入失敗（shell 回報寫入狀態，且兩次寫入 4 KiB 測試檔都失敗）時回報暫存目錄與 `df -k` 的可用空間，刪除本次暫存的檔案（保留 session 標記），連線保持；只有 Target 回報每個 `rm` 都成功時才說「已清除本次暫存檔」，`rm` 失敗或清理命令沒有得到回覆時改說「未能確認已清除本次暫存檔」。若連輸出擷取檔都無法建立，命令不會執行。命令結束後複製輸出時若空間不足（複製失敗或比原始輸出短），不會回傳被截斷的輸出，而是回報暫存空間不足，且錯誤訊息明說命令已執行（`Serial 命令已執行，但輸出無法寫入 Target 暫存目錄…`）；重試前應先查證。
- **回到主控台**：`gui_mode(false)` 會等待執行中的操作，還原接管時修改的 tty 設定（`stty -g` 快照；沒有快照但有 `stty` 時用 `stty sane`），刪除暫存檔並在目錄已空時移除暫存目錄（見「暫存目錄」），恢復主控台事件串流；之後可再次 `gui_mode(true)`。主控台串流中被兩次讀取切開的多位元組 UTF-8 字元會等下一次讀取補齊再送出（與 SSH 相同），不會變成替代字元。桌面裝置視窗以「回到主控台」提供；MCP 沒有主控台，若 session 已回到主控台（例如裝置重開機後自動登入），再次 `session_connect` 會重新接管。
- **限制**：線路雜訊仍可能被 tty 解讀成 Ctrl-C，在沒有 `stty` 的 target（例如 OpenWrt）上也可能是 Ctrl-Z，中斷或停止命令；Ctrl-D 只在 session shell 不支援 `ignoreeof` 時才可能登出 shell（支援時 GUI 模式期間 shell 忽略 EOF；macOS bash 3.2 已測，BusyBox ash 未在本變更實測）。本實作不防止，只在之後偵測（回到主控台）。直接輸入的一行被雜訊改成另一個命令時，該命令會執行（見「失敗分級」(3)）；只有經校驗的腳本不受影響。執行中的命令遇到重新同步會被 Ctrl-C 中斷。命令啟動的背景程序若繼承 stdout／stderr（例如 `daemon &`），呼叫返回後仍會繼續寫入 Target 上的輸出擷取檔：擷取檔在複製後即刪除，但仍開啟的已刪除檔案照樣佔用 Target 暫存檔案系統（常是 RAM 上的 tmpfs）的空間，直到該程序結束或關閉它；`max_bytes` 只限制 PC 複製回來的輸出，不限制 Target 上的寫入，可能填滿暫存檔案系統。需要長期執行的背景程序應自行把輸出導向其他地方（例如 `>/dev/null 2>&1`）。

連線設定採欄位白名單寫入，排除密碼、密語與私鑰內容。修改操作在連線內排隊，執行前重新檢查 session generation；重連不會把舊操作送到新 Target。

## 測試

`npm test` 先產生前端資源，再以 `cargo test --workspace` 測試 typed source 路由、真實 macOS CLI 檔案／程序操作、讀寫衝突、憑證設定、Serial framing 與 Rust SSH client。SSH server 僅為測試 fixture，以 Node 啟動，綁定 loopback；不隨桌面 app 發行。

`npm run test:ui` 使用實際 Tauri／WKWebView 和 Rust IPC，在獨立暫存目錄驗證桌面操作。測試入口只編入 debug binary，且需明確設定測試環境；release binary 不包含這個命令。

真實 Embedded Linux、BusyBox 與 Serial 硬體相容性仍需逐台驗證。免 agent 的 Shell 操作不是檔案交易；版本檢查和替換之間，以及 PID 核對和 signal 之間，仍存在競態。
