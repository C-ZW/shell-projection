# Interface languages / 介面語言

Shell Projection supports English (`en`) and Traditional Chinese (`zh-TW`). Traditional Chinese is the initial default.

Open **Settings → Interface language** to change languages. The app checks for unsaved editor buffers, app drafts, and pending interactive operations first. After confirmation it flushes preferences and reloads the desktop. Tool windows close; connected devices and background file jobs remain available. Remote external-editing copies stay on disk. Reopen the required tools after the change.

The choice is saved in the trusted desktop WebView’s local storage (`projection.language`), independent of device profiles. It survives application restarts. Clearing the app’s WebView data resets the language. Native menus and app-provided dialog labels follow this choice; operating-system dialog buttons follow the Mac’s system language.

Built-in controls, status text, validation and common backend errors are translated. Device names, paths, file contents, terminal/command output, and user-authored custom/HTML/web apps retain their original content. Unknown native errors show an English explanation with the original diagnostic for troubleshooting. Stable operation names, request fields and error codes do not change with the interface language.

## 繁體中文

從 **系統設定 → 介面語言** 選擇 English 或繁體中文。請先儲存編輯器與 App 草稿，並等待目前操作完成。確認切換後，桌面會重新載入、工具視窗會關閉；裝置連線、背景檔案工作與本機外部編輯副本會保留，之後可重新開啟所需工具。

語言選擇會記住到下次啟動。清除桌面的 WebView 資料會恢復預設繁體中文。檔名、路徑、裝置名稱、檔案內容、命令輸出及自行撰寫的 App 不會被自動翻譯；系統檔案對話框的按鈕則遵循 macOS 語言。

## Maintaining translations

- Dynamic built-in strings use `t(zh, en, params)` with named placeholders. Keep both placeholder sets identical.
- Static HTML is translated once, before application scripts insert user content. Add its English mapping to `staticEnglish` in `i18n.js`.
- Never pass arbitrary file/app/command data through a generic translator or a live DOM translation observer.
- `error-i18n.js` translates the error boundary using exact messages or anchored patterns that preserve diagnostic values.
- Run `npm run test:i18n` and `npm run test:i18n:ui`. Isolated native UI tests require macOS 14+ and use a separate WebKit data-store identity for each test root.
