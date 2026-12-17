# Audio Hijack VoxLock Filter

Audio Hijack 4 で登録した話者の声を抽出するための試作です。現在は録音ファイルの分離と、AUv2 のゲイン調整を個別に試せます。

**試験用 AU の「Voice Filter Gain Test」は原音を通します。** 音声分離機能はまだ AU に組み込まれていません。録音専用のセッションで使い、会議や BlackHole には接続しないでください。

## ビルド環境

Apple Silicon 搭載の Mac、Xcode Command Line Tools、Rust 1.95 以上と Cargo を使います。動作確認に使った Rust は 1.100.1 です。以下はこのリポジトリのルートから実行します。

## 録音から話者の声を抽出する

`voice-check` は sherpa-onnx 2.0.4 と VoxLock INT8 を使うオフライン処理用 CLI です。初回ビルド時にネイティブライブラリの取得が発生する場合があります。取得済みの静的ライブラリを使う場合は、ビルド前に `SHERPA_ONNX_LIB_DIR` を展開先の `lib` ディレクトリに設定します。

| 配布物 | SHA-256 |
| --- | --- |
| [macOS arm64 静的ライブラリ](https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/sherpa-onnx-v2.0.4-osx-arm64-static-lib.tar.bz2) | `9ad41dac6b0dec78a6750a494eb596c9eadce91e0f232bfe1b361b1ced7cd25e` |
| [VoxLock INT8 モデル](https://github.com/k2-fsa/sherpa-onnx/releases/download/speech-enhancement-models/sherpa-onnx-voxlock-int8.tar.bz2) | `bcb947f9e8676d3e963f6048b0088505c84f0843bfdc88cb26dde3264d81570b` |

モデルのアーカイブを Git 管理外で展開し、展開先の親フォルダの絶対パスをシェル変数 `VOICE_DATA` に設定します。

`~/Music/Audio Hijack/` に本人だけの登録音声 `my_voice.wav`（3秒以上）と分離したい録音 `test_mix.wav` を用意してください。どちらもモノラルの 16 bit PCM WAV を使います。登録は 16 kHz または 48 kHz、分離する録音と出力は 16 kHz です。録音には話者の同意を得てください。

```bash
cargo run --quiet --release --locked --manifest-path voice-check/Cargo.toml -- \
  --enroll-model "${VOICE_DATA:?}/sherpa-onnx-voxlock-int8/enroll.onnx" \
  --chunk-model "$VOICE_DATA/sherpa-onnx-voxlock-int8/chunk_int8.onnx"
```

同じフォルダに `result.wav` を新規作成します。既存ファイルは上書きしません。再試行時は `--output "$HOME/Music/Audio Hijack/result-2.wav"` などを追加してください。

`--audio-dir` で既定のフォルダを変更できます。`--voice-sample`、`--input`、`--output` に直接指定したパスが優先され、相対パスはコマンドの実行場所を基準にします。録音と結果は Git やクラウド同期の対象に含めないでください。

分離結果に別の話者の声が残ることがあります。本人認証や機密保持には使えません。

## 録音試験用 AUv2 をビルドする

Truce CLI 7.0.2 を使います。下記の手順で `voice-filter/target/bundles/Voice Filter Gain Test.component` が生成されます。Mac へのインストールは行いません。

```bash
cargo install --git https://github.com/truce-audio/truce --tag v7.0.2 --locked cargo-truce
(
  set -eu
  cd voice-filter
  export CLANG_MODULE_CACHE_PATH="$PWD/target/clang-cache"
  export RUSTFLAGS="--remap-path-prefix=$HOME=/local"
  export CFLAGS="-ffile-prefix-map=$HOME=/local"
  cargo truce build --au2
  codesign --verify --strict "target/bundles/Voice Filter Gain Test.component"
)
```

## テスト

```bash
cargo test --locked --manifest-path voice-check/Cargo.toml
cargo test --locked --manifest-path voice-filter/Cargo.toml --no-default-features --features au,rt-paranoid
```

実モデルのテストは、`VOXLOCK_MODEL_DIR` にモデル2個が入ったディレクトリを指定して実行します。

```bash
VOXLOCK_MODEL_DIR="${VOICE_DATA:?}/sherpa-onnx-voxlock-int8" \
  cargo test --release --locked --manifest-path voice-check/Cargo.toml -- --ignored
```

## ライセンス

Truce と生成テンプレートの条件は [THIRD-PARTY.txt](voice-filter/THIRD-PARTY.txt) に記載しています。[sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx/blob/v2.0.4/LICENSE) と外部モデルには各配布元の条件が適用されます。本プロジェクトの独自部分のライセンスは未定です。
