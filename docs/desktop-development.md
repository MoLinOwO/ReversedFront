# 桌面架構與維護

## GPUI 遷移狀態（2026-11-07）

開發版已由 Tauri runtime 改為 GPUI Kit 0.9.0 + gpui-webview 0.9.0 + lb-wry 0.53.3。GPUI 建立並管理原生視窗；Wry 在視窗內載入官方遊戲與已編譯 Mod。GPUI 不負責執行遊戲 JavaScript。

此遷移納入 3.3.0 發版。Rust 專案位於 `desktop/`，安裝包使用 `@crabnebula/packager` 0.11.2 與根目錄 `packager.json`；原有 Tauri 執行期、CLI 與設定檔均已移除。安裝識別和更新格式維持相容。

## 資料流與相容契約

```text
GPUI 視窗 → 原生 WebView → 本機 HTTP 遊戲頁面／已編譯 Mod
                                   ↓ invoke(command, args)
                           native_bridge.js → ipc.rs
                                   ↓ 驗證來源及參數
                          commands.rs → DesktopHost
                                   ↓
                   SQLite／素材下載／GitHub 更新／視窗操作
```

- `gpui_host.rs` 持有 WebView、獨立 profile、Tokio runtime 及程序槽位鎖；GUI 操作回到 GPUI 執行緒。
- `host.rs` 提供後端所需路徑、資源管理與退出／全螢幕通道。
- `commands.rs` 保留既有 24 個桌面命令、camelCase 參數及回傳格式。
- `native_bridge.js` 在可信任的本機頂層頁面注入；`__RF_DESKTOP__` 為新入口，`__TAURI__.core.invoke` 保留給既有 Mod。商城及 Discord iframe 不取得原生橋接。
- IPC 驗證本機 origin、每次程序啟動的 capability、頁面識別、參數與大小；過期頁面回覆會被忽略。HTTP 靜態服務不提供帳號庫、設定 JSON 或 Mod 原始碼。
- 城鎮資訊、勢力圖、飛機／港口航線、商城和 Discord 懸浮窗沿用既有網頁模組。Windows 原生 WebView 會覆蓋同範圍的 GPUI 控制項，因此遊戲浮層繼續由 DOM 顯示。
- 帳號庫與素材沿用既有路徑：開發版位於 `web/`；Windows 發行版優先使用可寫入的執行檔目錄，其他情況使用既有應用程式資料位置。`accounts.db` 不進入安裝包。
- 每個程序持有獨立槽位和 WebView profile；SQLite WAL 與帳號設定契約維持原狀。更新仍需先關閉其他程序，更新鎖保留至父程序真正退出，下載檔仍進系統下載資料夾。

## 開發與驗證

安裝 Node.js、Rustup 及平台原生建置工具後，於專案根目錄執行：

```sh
npm ci
npm run dev
npm test
npm run build
npm run bundle
```

Rust 由 `rust-toolchain.toml` 固定為 1.99.1。Mod 原始碼只留本機；公開倉庫及 GitHub Actions 使用既有編譯 bundle，發版檢查會拒絕私人資料及 Mod source map。

開發執行檔位於 `desktop/target/debug/rf-desktop.exe`（Windows），正式安裝包輸出至 `desktop/target/packages/release/`。Windows 產生 NSIS `.exe` 與 WiX `.msi`；macOS 產生 `.app`／`.dmg`；Linux 產生 `.AppImage`／`.deb`。Windows 安裝流程會在缺少 WebView2 時驗證並執行 Microsoft 的引導安裝器。

正式發布前使用 `node scripts/set-version.cjs vX.Y.Z` 同步 npm、packager、Cargo 及 lockfile 版號，新增 `docs/releases/vX.Y.Z.md` 更新說明，再提交已編譯 Mod。GitHub 工作流程要求 tag 和已提交版號一致；各平台產物先存為 Release 草稿，待更新清單與 Mod 上傳完成才正式公開，避免使用者收到不完整版本。

### 更新官方遊戲前端

官方前端取自 Android 安裝包解開後的 `RFfiles/assets`（3.4.0 內建官方 3.2.0，`web_version` 20261205）。`web/` 只收 `static/`、`tiles/`、`asset-manifest.json`、`favicon.ico`、`transporter.html`；`passionfruit/` 由執行期下載，`index.android.bundle`、`dexopt/` 等 Android 專用檔不收。

1. 先逐檔比對 `static/`、`tiles/` 雜湊，只替換有變動的檔案，並覆蓋 `asset-manifest.json`。
2. `web/index.html` 保留桌面端版本：標題 ReversedFront、先載入 `desktop_bridge.js`、最後載入 Mod；只改 `main.*.css`／`main.*.js` 檔名。
3. 檢查橋接層與 Mod 依賴的官方 class（`Login_*`、`PortalMap_*`、`ShortMessage_*`）、路由（`users/log_in`、`portalmap`、`store/*`）與 websocket 事件（`cities`、`city_sites`、`city_bonuses`）仍存在。官方中文字串以 `\uXXXX` 跳脫儲存，比對時需轉碼。
4. `window.deviceInfo` 不可設定 `app_version`，讓官方前端使用內建版號；伺服器依此判斷強制更新。
5. 以開發版實測自動登入、主大廳、城鎮地圖、懸停名稱、航線及城鎮資訊視窗後再發版。

若草稿版本因發布流程失敗，可修正 main 的 workflow，再從 Actions 的 Release → Run workflow 輸入既有 tag。流程會重新 checkout 該 tag，桌面內嵌 Mod ref 與更新清單也使用該 tag 的 commit；不需要改寫已推送標籤。macOS `lipo -verify_arch` 的輸入檔必須放在旗標之前。

三個平台已上傳完成時，可勾選 `publish_only` 只重試 Mod／更新清單及公開步驟；完整性檢查仍要求所有平台安裝包齊全。草稿需從 Release 列表取得 ID，且下載網址使用暫時的 `untagged-*`；產生更新清單前轉為正式 tag 網址，再由既有驗證器檢查來源、名稱及上傳狀態。

Windows 可選擇在啟動前設定 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9227`，再於另一個終端執行：

```sh
node scripts/desktop-smoke.cjs
node scripts/desktop-smoke.cjs --require-map
```

這些檢查連到桌面端內的 WebView，不開外部瀏覽器，不輸出帳密。`--require-map` 需要先停留於城鎮地圖；停留主大廳時失敗屬預期。平常啟動不設定除錯埠。

本機已驗證 Windows 原生視窗、自動登入、主大廳、城鎮地圖、Mod 載入、現有語言／音量設定讀取、退出提示資料與橋接拒絕非法命令。多程序鎖、更新鎖生命週期、命令參數與橋接例外有回歸測試。兩個不同真實帳號同時登入、實際更新安裝、商城付款、macOS／Linux 實機仍待驗證。

獨立打包器已成功產生 Windows 開發測試用 NSIS／MSI，MSI 內容檢查未發現帳號庫、私人設定、憑證或 source map。這些測試包位於 `desktop/target/packages/debug/`，尚未安裝、發布，不能當作正式 Release 散佈。MSI 升級識別依既有工具的預設算法保留；跨版本實際安裝仍須另行驗證。

安裝圖示使用有效的 `icon.png`（512×512）及 `icon.ico`，macOS ICNS 由打包器轉換。舊 `icon.icns` 實際為 ICO 格式，不可直接指定給 macOS 安裝包。
打包時 Windows 只選 ICO，macOS／Linux 只選 PNG，避免 macOS 解碼舊 ICO 內的 RGB 圖片失敗；重建既有 3.3.0 標籤時由 workflow 套用相同選擇。

3.3.1 修正 NSIS 的 1024 字元限制：WebView2 腳本以 `File` 內嵌並解至 `$PLUGINSDIR`，透過短 `-File` 指令執行，不再將完整 Base64 塞進 NSIS 指令。MSI 沿用同一來源腳本的完整編碼命令。`node --test scripts/windows-installer.test.cjs` 會實際編譯、執行隔離的 NSIS 前置程序，驗證長腳本、含空白路徑及失敗阻擋；不安裝遊戲或修改帳號資料。Windows CI 在打包器備妥 NSIS 後執行此檢查，通過才上傳。

CI 的 Rust 測試以 `RUST_TEST_THREADS=1` 依序執行：macOS 曾在子程序測試並行時出現槽位鎖釋放斷言失敗，因此先隔離測試程序的影響。槽位測試仍同時持有兩把鎖，保留全部斷言；若單獨執行仍失敗，須繼續調查，不以重試或延遲掩蓋。

## 平台限制及依據

- Windows 使用 WebView2，按上游範例關閉 GPUI DirectComposition，讓原生子視窗正常顯示。
- macOS 使用 WKWebView，目前打包最低版本設定為 macOS 15。
- Linux 在建立持久化 WebContext 前初始化 GTK，並明確選擇 X11；Wayland 工作階段需有 XWayland，並安裝 WebKitGTK 4.1、GTK 3 與 GPUI 所需圖形函式庫。
- `gpui-webview` 上游標記為實驗性整合，不能將 Windows 驗證結果視為所有平台已通過。

參考：[GPUI 官方介紹](https://gpui.rs/)、[GPUI Kit WebView 0.9.0](https://gpui-kit.com/docs/webview/)、[上游 WebView 範例](https://github.com/longbridge/gpui-kit/tree/main/examples/webview)、[獨立打包器文件](https://docs.crabnebula.dev/packager/)。
