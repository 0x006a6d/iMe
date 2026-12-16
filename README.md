# iMe

macOSの入力ソースインジケーターをパクったWindows IMEインジケーター。

IMEを切り替えると、キャレット（またはマウスカーソル）付近に「あ」「A」がポップアップ表示される。

## 動機

Windowsでは、IMEが日本語なのか英語なのかタスクバーの小さい「あ/A」を見るしかない。macOSには切り替え時にカーソル付近にポップアップが出る機能がある。それのパチモン。

## ビルド

Rustで書いてある。Windows上なら

```
cargo build --release
```

WSLなどLinuxからは、ターゲット `x86_64-pc-windows-gnu` と mingw-w64 を入れて

```
cargo build --release --target x86_64-pc-windows-gnu
```

できた `iMe.exe` を好きなフォルダに置く。

## 使い方

`iMe.exe` を起動する。ウィンドウもコンソールも出ない。終了はタスクマネージャーか `taskkill /im iMe.exe`。

## 設定

`iMe.example.toml` を `iMe.toml` という名前で `iMe.exe` と同じフォルダに置き、値を書き換える。ファイルが無いとき、書かなかった項目は下の値になる。変更は起動し直すと反映される。

```toml
always_show = false        # true: 常時表示 / false: 切替時のみ表示
hide_delay_ms = 800        # 消えるまでの時間(ms)
font_size = 14
color_ja = "#2563EB"       # 日本語モードの色
color_en = "#444444"       # 英語モードの色
show_on_app_switch = true  # true: アプリ切替時も表示 / false: 同一アプリ内のみ
show_on_focus = true       # true: テキスト入力欄にフォーカス時に表示 / false: IME切替時のみ
show_on_ctrl = false       # true: Ctrlキーだけを押して離したときに今の状態を表示
```

`show_on_ctrl` は、Windowsの「Ctrlキーを押したときにポインターの位置を表示する」と同じ押し方で出る。Ctrl+C のように他のキーやマウスのボタン・ホイールと組み合わせたときは出ない。

## 仕組み

- `ImmGetDefaultIMEWnd` + `SendMessageTimeoutW` でIME状態をポーリング（50ms間隔）。問い合わせは200msで打ち切る。打ち切りの無い `SendMessageW` だと、応答しないウィンドウに当たったときに監視が止まり、以後何も表示しなくなる
- `GetGUIThreadInfo` でキャレット位置を取得（取れないアプリではマウス位置にフォールバック）
- 半透明のレイヤードウィンドウで表示
- Ctrlキーの検出は Raw Input（`RegisterRawInputDevices`）
- 起動時に `SetProcessDpiAwarenessContext` でDPI対応を宣言する。宣言しないと `GetGUIThreadInfo` が返す `rcCaret`（対象アプリの物理ピクセル）と `ClientToScreen` が仮想化するクライアント原点が混ざり、画面を拡大表示している環境ではキャレットが右下に行くほどポップアップが離れ、最後は画面外に出る

## キャレット位置について

Win32標準コントロールを使うアプリではキャレット位置に表示される。ブラウザやVSCodeなど自前描画のアプリではキャレットが取れないため、マウスカーソル付近に表示される。
