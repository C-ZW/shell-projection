# 單人自訂 App

自訂 App 是本機保存的宣告式定義，將表單、畫面與 CLI 操作組合成桌面工具。不含帳號、團隊或應用商店。MCP 只能用 `app_describe` 檢視定義，不能執行這類 App；由 Agent 撰寫的 App 見 [html-apps.md](html-apps.md)。

## 使用方式

1. 左上角系統選單 →「自訂 App」→「建立 App」。預設使用日誌查看器。
2. 編輯名稱、圖示或 JSON 定義，按「套用預覽」驗證。
3. 在預覽選擇 target，填入日誌的絕對路徑，按「試跑讀取」。預覽會真的執行命令，可查看 stdout、stderr 與 exit code。
4. 按「儲存 App」，即可從桌面雙擊或 App 清單開啟獨立桌面視窗；開啟後可由底部視窗切換列切換。
5. App 程式庫提供編輯、複製、移除與匯出。匯入會先開啟編輯器，不會直接安裝或自動執行命令。

第一版透過元件定義組合畫面，進階設定使用 JSON，沒有拖放式版面編輯器或任意 HTML／JavaScript 插件。範本包含日誌查看器、可追加文字的測試筆記，以及讀取系統資訊的空白 App。

可直接匯入 [log.json](../examples/custom-apps/log.json)、[notes.json](../examples/custom-apps/notes.json)、[blank.json](../examples/custom-apps/blank.json)。測試筆記需要自行指定檔案；「追加筆記」會在所選寫入裝置建立或追加該檔案。

## 定義格式（version 1）

| 欄位 | 意義 |
| --- | --- |
| `name`、`icon`、`description` | 名稱、內建圖示名稱與說明 |
| `targets` | target 別名與顯示名稱，例如 `{"device":"日誌裝置"}` |
| `inputs` | 表單參數，支援 `text`、`number`、`textarea`、`password` |
| `implementation.read` | 具名讀取操作，每個操作分別指定 `target`、`program`、`args`、`parser` |
| `implementation.write` | 具名修改操作，與讀取路由分開 |
| `views` | `text`、`output`、`list` 或 `table`，`source` 指向讀取操作 |
| `actions` | 按鈕的 `id`、`label`、修改 `operation`、完成後的 `refresh` 來源；可選 `confirmation` 文字 |
| `refresh_seconds` | 建議更新間隔；0 使用 5 秒作為初始值，使用者可在視窗勾選自動更新並調整為 5–3600 秒 |
| `read_on_open` | 設為 true 時，選好 target 且參數有效後讀取；關閉再開啟既有視窗也重新讀取 |

每個 input 有 `id`、`label`、`kind`、`default`、`required`；整數 input 可設 `min`／`max`。參數不會自動保存到 App 定義，要保留預設值請在編輯器設定 `default`。一般欄位的運行時輸入、target 綁定及更新設定會另存至 `app-state.json`，下次開啟 App 時還原，不會改寫可匯出的定義。預覽的試跑值不保存。

圖示可用 `file`、`folder`、`terminal`、`processes`、`editor`、`settings`、`launcher`、`computer`。

範例讀取 binding：

```json
{
  "target": "device",
  "program": "sh",
  "args": ["-c", "tail -n \"$2\" \"$1\"", "app", "{{path}}", "{{lines}}"],
  "parser": "text",
  "timeout_seconds": 15
}
```

`{{path}}` 等佔位符只引用已宣告的 input。Rust 先展開 args，再分別做 POSIX Shell quoting。Shell 腳本固定寫在 `-c` 後，使用 `$1`／`$2` 接收資料；驗證器拒絕在 Shell 的 `-c` 腳本中直接嵌入 `{{參數}}`。這是給可信任作者的防呆檢查，不是沙箱。規則：Shell（`sh`、`bash`、`dash`、`zsh`、`ksh`、`ash`、`mksh`、`fish`、`csh`、`tcsh`）只在「命令位置」才會被辨識：program 本身，或下列包裝程式之後的命令字（`env`（含 `-u`／`-C`／`-S` 與 `NAME=值`）、`busybox`、`nice`、`nohup`、`timeout`、`sudo`、`doas`、`setsid`、`exec`、`command`；可串接，例如 `nice -n 5 env sh`）。若該 Shell 之後出現 `-c` 類旗標（`-c`、`-ec`、`-lc`，之前或之後可夾 `--`、`-x`、`-o 名稱` 等選項），則緊接其後第一個非選項參數（即腳本）不可含 `{{…}}`；腳本之後的參數是位置參數，可以使用佔位符。不會被檢查的情況：其他程式的資料參數即使名為 `sh`（例如 `printf '%s' sh -c {{x}}`、`grep sh -c {{x}}`）、不在上列包裝程式之後的 Shell（例如 `xargs sh -c …`）、以其他直譯器執行的程式碼（`python -c`、`perl -e`、`awk`、`sed` 腳本、`eval`）、改過名稱或經符號連結的 Shell、腳本檔內容、以及 `-c` 前已出現腳本檔名的呼叫（`sh script.sh -c {{x}}`，`-c` 屬於腳本）。包裝程式有未列出的帶值選項時，值會被當成命令字，之後不再檢查。自訂程式仍需正確處理參數，例如避免把使用者值交給 `eval`。

`parser` 支援：

- `text`：完整 UTF-8 字串，用於文字或輸出區。
- `lines`：逐行字串陣列，用於列表。
- `json`：JSON 值。表格需要物件陣列，列表需要陣列。

JSON 解析失敗或非零 exit code 會顯示錯誤並保留原始輸出。表格最多顯示 500 筆及 30 欄，列表最多 1000 筆，完整命令輸出仍可展開查看。空陣列顯示「沒有資料」。

## Target 與讀寫路由

```text
App 表單與畫面
 ├─ AppReadSource  → implementation.read[operation]  → target 別名
 └─ AppWriteSource → implementation.write[operation] → target 別名
                                                       ↓
                                        啟動時的 target 綁定
                                                       ↓
                                   這台 Mac／目前連線的裝置
```

現有內建工具使用固定 Rust operation enum；自訂 App 使用獨立的動態操作名稱與 `AppReadSource`／`AppWriteSource`，遵循相同讀寫分離原則。動態操作不必修改內建 enum。

同一個 App 可以把 reader 綁到已連線裝置、writer 綁到本機 Mac，也可綁到同一裝置。桌面可以同時保持多個 SSH、Serial 與本機 session，每個 target 別名各自綁定到一個已儲存的連線，也可綁定到明確選擇的本機 Mac。不要把「目前連線」當成永久裝置身分：每個儲存的連線都有固定 `profile-…` ID。連線變動會保留綁定、標記資料過期並暫停讀取；原裝置再次連接後，依 App 的開啟讀取與自動更新設定恢復讀取。Rust 同時檢查固定連線 ID 與 session generation，另一個連線或舊請求不能套用到新 session。

App 定義不包含連線帳密，也不會匯出 runtime 的 target 綁定。明確選擇的「這台 Mac」不依賴活動連線，斷開 SSH 不會把它改成另一個 target。

## 執行與生命週期

- 所有自訂命令在 PC Rust 主程序經 transport 執行；Target 不必安裝專用服務。
- 單次命令 1–60 秒、stdout 與 stderr 合計上限 1 MiB；App 定義上限 256 KiB，最多 64 個 App。
- 自訂 App 的命令不重播修改命令。一個視窗內的命令依序執行；不同 App 或不同裝置的命令不互相阻擋（讀取可同時進行，同一裝置的修改命令仍依寫入鎖一次一個）。命令以開始時讀取的定義執行完畢；執行中儲存或移除定義不會被拒絕，也不影響該次命令，之後的命令會因版本不符而要求重新開啟視窗；已連線 target 的修改與既有工具共用寫入鎖。
- 修改成功後只重新讀取 action 指定的來源。修改與重新讀取不是交易；如果修改成功但讀取失敗，原修改結果仍顯示在按鈕輸出區。
- 自動更新只呼叫 read source，視窗最小化、顯示桌面或頁面不可見時略過更新；關閉視窗停止計時器。參數修改會停止排程並標記舊資料，需手動重新讀取。
- 操作中暫停表單編輯並等待結果再關閉該視窗。逾時、斷線與不確定結果會回報錯誤；不宣稱遠端程序一定已停止。
- App 定義的未儲存變更納入退出確認。保存採私有權限暫存檔與 rename，並透過 revision 阻止舊版本覆寫。
- App 定義保存為 app data 目錄的 `custom-apps.json`，使用設定另存為 `app-state.json`。操作結果與原始輸出只在本次視窗內保留，不會自動寫入永久日誌。

read／write 是作者宣告的語意分類，並非作業系統層級的唯讀沙箱。定義中的程式以所選 target 的登入帳號執行，匯入的命令應在編輯器檢查後再試跑或安裝。網頁 App 的外部 WebView 不會取得自訂 App 的 IPC 能力。

本機 Mac 已完成真實命令與原生 UI 測試。SSH／Serial 共用 transport；自訂指令是否存在、旗標是否相容仍由所選裝置決定，目前未宣稱所有 Embedded Linux 皆已驗證。

## 記住使用設定

安裝後的 App 會自動保存一般表單值、具體的連線 ID、自動更新開關與秒數。畫面底部顯示保存狀態；App 視窗關閉與整個程式退出前等待設定寫入完成，保存失敗會顯示錯誤並取消退出。「恢復使用設定」清除該 App 記住的值，回到定義的預設值及未綁定狀態；移除 App 同時移除其使用設定。

App 定義更新後，只還原仍存在且型別相同的一般欄位，停用上次的自動更新，先由使用者檢查。操作結果不寫入設定檔；重開後需要重新讀取，不能把上次輸出誤當成目前狀態。尚未連線時，仍會顯示並保留原裝置綁定，可按旁邊的「連線…」開啟該連線設定。程式不會自動建立 SSH 連線或重播修改操作。

敏感欄位使用 `"kind":"password"` 或 `"sensitive":true`，只能使用空預設值且不會保存使用值；一般欄位可設 `"remember":false` 停用保存。識別名稱含 password、passphrase、token、secret、api_key、apikey、credential 的欄位也會排除。自訂 App 作者仍需正確標記其他敏感資料。這是排除敏感值的功能，尚未加入 Keychain 密碼保存。

連線 ID 由類型及端點資訊穩定產生：SSH 使用主機、port、使用者；Serial 使用路徑與鮑率。本機活動連線也有固定 ID。修改顯示名稱、密碼驗證方式或私鑰路徑不會更換 ID；修改端點則視為另一個連線。既有沒有 ID 的連線檔會自動補上，保留主機指紋。這是連線設定識別，不是 Serial 硬體的不可變身分。

手動搬移到另一台電腦時，可在程式關閉後一起備份 `custom-apps.json`、`app-state.json` 和 `connections.json`，保留 App ID 與連線 ID 的對應；單一 App 的「匯出」仍只輸出定義，匯入視為新的 App，不帶私人使用值。找不到連線設定時會保留原參照並要求重新綁定，絕不自動換成目前連線。`local` 表示執行程式的這台 Mac，搬到另一台 Mac 就指向新電腦。
