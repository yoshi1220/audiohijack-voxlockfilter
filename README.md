# Audio Hijack VoxLock Filter

Audio Hijack 4 で、登録した話者の声を抽出する Apple Silicon 向け AUv2 エフェクトです。推論は Mac 内で行い、マイクの音声を自動で登録することはありません。

**録音評価用のソース版です。** まず録音専用セッションで確認してください。背景の声が残る場合や、負荷が高いと本人の声も途切れる場合があります。AU のバイパスや会議アプリの入力変更は防げません。本人認証や機密保持には使えません。

**初めて使う方へ**　[自作 AU の登録と Audio Hijack への組み込み手順](docs/audio-hijack.md)で、Finder での配置、声の登録、配線、録音の確認方法を説明しています。

## ビルド環境

Apple Silicon 搭載の Mac、Xcode Command Line Tools、Rust 1.95 以上と Cargo を使います。動作確認に使った Rust は 1.100.1 です。以下はこのリポジトリのルートから実行します。

## AU を作成して使う

Mac 上でビルドし、ローカル用にアドホック署名します。Developer ID 署名・公証済みの配布バイナリは含みません。

```bash
cargo install --git https://github.com/truce-audio/truce --rev 6b1b49fa9f98d48f3cbb5f622cea869a69e9eae3 --locked cargo-truce
./build-au.sh
```

1. ビルド時にネイティブライブラリ、モデル、ライセンスを取得します。スクリプトは SHA-256 を検査し、モデル2個をバンドルに追加してから署名とリンク先を確認します。ビルドに本人の録音は不要です。
2. Audio Hijack を終了し、最後に表示された `voice-filter/target/local.*/Voice Filter.component` を Finder で `~/Library/Audio/Plug-Ins/Components/` にコピーします。`target/bundles/` にある中間生成物にはモデルが入っていません。
3. 本人だけが話した3〜30秒の録音を `~/Music/Audio Hijack/my_voice.wav` に置きます。モノラルの 16 bit PCM WAV で、16 kHz と 48 kHz に対応します。マイクの機種や入力ビット深度に合わせて録り直す必要はありません。
4. ターミナルで `auval -v aufx Vf01 VxLt` を実行します。Audio Hijack を再起動し、セッションのサンプルレートを **48 kHz** に設定します。AU は 16 kHz でも動作する設計です。44.1 kHz などの未対応レートでは分離できません。
5. 録音専用セッションで `Input Device → Voice Filter → Recorder` の順につなぎます。Audio Unit Effects の **Voice Filter** を **On** にして、Recorder への直通線がないことを確認します。Off にすると原音が通ります。以前の **Voice Filter Gain Test** も原音を通す別の AU です。

### 操作と遅延

**Raw Fallback**（v0.0.2 から）は分離音声を出せない間の出力を選ぶスイッチです。Voice Filter ブロック自体は On のまま使います。

| Raw Fallback | 分離音声を出せない間 | 分離中 |
| --- | --- | --- |
| Off（既定） | 無音 | 分離音声 |
| On | 周囲の声も含む現在の原音 | 分離音声 |

この設定は初回の準備中、Batch の変更中、未登録、登録失敗、モデル異常、未対応レート、推論停止、音切れのときに有効です。登録 WAV やモデルの変更を検出したら、前の分離音声を止めて上の設定に従います。分離音声が用意できた時点で自動的に分離出力へ戻ります。入力がない場合や NaN、無限大を含む場合は On でも無音になります。Audio Hijack 自体が停止している間は、このスイッチで音声を通すことはできません。

声の分離はモノラルです。入力がモノラルならそのまま使い、ステレオなら左右を平均します。出力がステレオの場合は左右に同じ分離音声を送ります。原音を通すときはモノラル入力を左右に複製し、ステレオ入力は左右を保ちます。

原音は分離処理の遅延を加えずに通すため、切り替えの前後で音が飛んだり、同じ言葉が繰り返し聞こえたりすることがあります。背景の会話をそのまま流したくない場合は、セッションを再開する前に Raw Fallback が Off か確認してください。

**Batch** は一度に推論する長さです。80〜240 ms の範囲で8 ms 刻みに選択できます。既定は160 ms です。短くすると処理回数が増え、長くすると再生が遅くなります。変更時は未再生の音を破棄し、登録とバッファの準備をやり直します。

| Batch | 48 kHz で AU がホストへ申告する遅延 |
| ---: | ---: |
| 80 ms | 241.5 ms |
| 160 ms | 401.5 ms |
| 240 ms | 561.5 ms |

申告値には入出力機器や会議アプリの遅延を含みません。起動時には別途モデルの読み込み時間がかかります。

v0.0.5 では処理が追いつかないときに、古い入力と未再生の分離音声をまとめて破棄します。48 kHz・256フレームでの処理待ちの上限は Batch に56 ms を加えた長さです。既定の160 ms では216 ms です。推論が遅れて終わった場合も、その結果は再生しません。

大きな入力を分けて受け取ると、1バッチ分の音声がそろった時点で上限を超えることがあります。過負荷や入力の途切れを誤って検出しないよう、最初の呼び出しから2 ms 未満に届いた入力は合計8,192フレームまでを1ブロックとみなします。分離出力が足りないときは、ブロックの途中でもすぐに分離を止めます。

過負荷で分離が止まると、Raw Fallback が Off なら無音（`Muted: overload`）、On なら現在の原音（`Raw: overload`）になります。初回は実行中の推論が終わり次第、再登録を試みます。過負荷が続くと再試行の間隔を最長2秒まで延ばします。分離の再開には再登録とバッファの準備にも時間がかかります。

分離処理に入る信号が1秒以上ゼロで、直前の出力も1回分すべてゼロなら、無音が続く間は推論を休止します。小声を残すため、微小な音でも入力があれば推論を続けます。マイクが環境音を拾うと、話していない間も負荷は下がらないことがあります。

**Status** は処理中に更新されます。`Not enrolled` は登録ファイルが見つからない状態、`Preparing` は準備中、`Separating` は分離中です。`Raw: preparing` や `Raw: engine` など `Raw` で始まる表示は原音が通っていることを示します。`Muted` は無音です。表示に応じて WAV の形式、モデルの同梱、サンプルレート、処理負荷を確認してください。ホスト側で表示値を選択しても分離の可否は変わりません。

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

## テスト

```bash
cargo test --locked --manifest-path voice-check/Cargo.toml
cargo test --locked --manifest-path voice-filter/Cargo.toml --no-default-features --features au,rt-paranoid
```

実モデルのテストは `VOXLOCK_MODEL_DIR` にモデル2個が入ったディレクトリを指定して実行します。

```bash
VOXLOCK_MODEL_DIR="${VOICE_DATA:?}/sherpa-onnx-voxlock-int8" \
  cargo test --release --locked --manifest-path voice-check/Cargo.toml -- --ignored
```

AU の実時間試験はリリースビルドで実行します。試験用の録音は読み取り専用で扱い、結果の音声ファイルは作成しません。`BATCH_INDEX` を 0、10、20 に変えて順に実行すると、それぞれ 80、160、240 ms を試せます。

```bash
VOXLOCK_MODEL_DIR="${VOICE_DATA:?}/sherpa-onnx-voxlock-int8" \
REFERENCE_WAV="$HOME/Music/Audio Hijack/my_voice.wav" \
MIX_WAV="$HOME/Music/Audio Hijack/test_mix.wav" \
BATCH_INDEX=10 \
cargo test --release --locked --manifest-path voice-filter/Cargo.toml \
  --no-default-features --features au,rt-paranoid -- --ignored --test-threads=1
```

長時間の試験では `VOXLOCK_SOAK_SECONDS` に秒数を指定します。次の例は試験音声を3時間繰り返し、48 kHz・256フレームで処理します。結果の音声は保存しません。

```bash
VOXLOCK_MODEL_DIR="${VOICE_DATA:?}/sherpa-onnx-voxlock-int8" \
REFERENCE_WAV="$HOME/Music/Audio Hijack/my_voice.wav" \
MIX_WAV="$HOME/Music/Audio Hijack/test_mix.wav" \
BATCH_INDEX=10 VOXLOCK_SOAK_SECONDS=10800 \
cargo test --release --locked --manifest-path voice-filter/Cargo.toml \
  --no-default-features --features au,rt-paranoid --lib paced_stream -- --ignored --nocapture
```

登録した話者の声を含む試験音声を使ってください。固定遅延を除き、音源を1周するごとに出力の絶対値が一度でも 0.001 を超えたかを調べます。超えなかった周回数が `silent_loops` です。

1分ごとと試験終了時に、分離開始後の中断回数とそのうち過負荷による回数、分離できなかった合計時間と最長時間、入力キューにたまった最大フレーム数、`silent_loops` を表示します。

分離が始まらなかった場合や途中で中断した場合、または `silent_loops` が1以上になった場合は、最後まで処理を続けたうえで試験を失敗とします。1周に満たない短い試験でも、出力の絶対値が一度も 0.001 を超えなければ失敗します。

## ライセンス

Truce と生成テンプレートの条件は [THIRD-PARTY.txt](voice-filter/THIRD-PARTY.txt) に記載しています。[sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx/blob/v2.0.4/LICENSE) と外部モデルには各配布元の条件が適用されます。本プロジェクトの独自部分のライセンスは未定です。
