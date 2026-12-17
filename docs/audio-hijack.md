# 自作の Voice Filter を Audio Hijack 4 で使う

**登録は、Mac の所定のフォルダに `Voice Filter.component` をコピーして Audio Hijack を起動し直すだけです。** Audio Hijack が自動で検出します。アプリ内でファイルを指定したり、開発者アカウントを登録したりする操作はありません。

このページでは Apple Silicon の Mac と Audio Hijack 4.6.1 で、マイクから入った声を分離してローカルに録音するところまでを説明します。会議や BlackHole に接続せずに試してください。

## 1. 完成したプラグインを見つける

v0.0.1 の Release にある「Source code」はソース一式です。まだビルドしていない場合は、展開したフォルダで [README のビルド手順](../README.md#au-を作成して使う) を実行してください。

1. `./build-au.sh` が最後に表示する `Local component:` の右側を確認します。`voice-filter/target/local.XXXXXXXX/Voice Filter.component` のように、毎回異なる名前のフォルダに完成品ができます。
2. Finder で **移動 → フォルダへ移動**（⇧⌘G）を選び、表示されたパスの先頭から `local.XXXXXXXX` までを貼り付けて Return を押します。実際に表示されたフォルダ名を使ってください。
3. 中にある **Voice Filter.component** を選び、⌘C でコピーします。拡張子が見えない場合は ⌘I の「名前と拡張子」で確認できます。

`target/bundles/` にも同名のファイルがあります。こちらはモデルが入る前の中間生成物です。必ず `local.` で始まるフォルダの完成品を使ってください。

## 2. Mac に AUv2 を登録する

1. 録音が終わっていることを確認して、Audio Hijack を ⌘Q で終了します。
2. Finder で ⇧⌘G を押し、次の行を貼り付けて Return を押します。

   ```text
   ~/Library/Audio/Plug-Ins/Components/
   ```

   先頭の `~` は自分のホームフォルダです。フォルダがない場合はターミナルで `mkdir -p "$HOME/Library/Audio/Plug-Ins/Components"` を実行し、もう一度開きます。
3. ⌘V で **Voice Filter.component** を丸ごと貼り付けます。すでに同名のものがある場合は、下の「更新と取り外し」を先に確認してください。
4. ターミナルで次の2行を順番に実行します。これは配置後の確認です。

   ```bash
   codesign --verify --strict "$HOME/Library/Audio/Plug-Ins/Components/Voice Filter.component"
   auval -v aufx Vf01 VxLt
   ```

   1行目は通常、成功すると何も表示しません。2行目で **AU VALIDATION SUCCEEDED** が出れば、macOS でこの AU を読み込めています。声の登録と分離は次の手順で確認します。
5. Audio Hijack を起動し、**Session List → New Session → Blank** で空のセッションを作ります。右側の **Blocks** の検索欄に `Voice Filter` と入力します。**Audio Unit Effects** に **Voice Filter**（Voice Filter Lab）が出れば検出完了です。

Mac 全体の配置先 `/Library/Audio/Plug-Ins/Components/` も検索されます。同じ AU は1か所だけに置いてください。詳しくは [Apple のインストール先一覧](https://support.apple.com/ja-jp/102239) と [Rogue Amoeba の外部 AU 導入手順](https://www.rogueamoeba.com/support/knowledgebase/?product=Audio+Hijack&showArticle=Misc-Third-Party-Audio-Units) を参照してください。

## 3. 自分の声を用意する

本人だけが話す **3秒以上、できれば約30秒** の WAV を用意します。すでに次の条件を満たすファイルがあれば、そのまま使えます。

| 項目 | 設定 |
| --- | --- |
| 保存先 | `~/Music/Audio Hijack/my_voice.wav` |
| 形式 | WAV、16 bit 整数 PCM、モノラル |
| サンプルレート | 48 kHz または 16 kHz |

Audio Hijack で録る場合は、別の録音専用セッションに **Input Device → Recorder** だけを置きます。マイクを選び、Recorder の形式を上表に合わせ、静かな場所で話してください。録音を停止してから Finder で保存先とファイル名を合わせます。MP3 の拡張子を変えても WAV には変換されません。

Voice Filter は開始時にこのファイルを読みます。先頭30秒までの中から音の強い3秒間を使うため、ほかの人の声や大きな物音が入っていないか聞き直してください。WAV は Mac 内に保管し、プラグインには入れず、公開や共有もしないでください。

## 4. 録音用セッションにつなぐ

手順2で作った空のセッションを開き、停止した状態で設定します。

1. 右側の **Info → Settings → Sample Rate** で **48.0 kHz** を選びます。Recorder の録音形式とは別の設定です。Automatic で 44.1 kHz になると分離できません。[サンプルレートの仕組み](https://rogueamoeba.com/support/knowledgebase/?showArticle=AudioHijack-SampleRateInfo)
2. **Blocks** に戻り、検索欄をクリアします。次の3個を、左から同じ高さにドラッグします。Input Device をクリックして使用するマイクを選びます。

   ```text
   Input Device  ──→  Voice Filter  ──→  Recorder
     マイク             分離処理           録音
   ```

3. **Voice Filter をクリックして、右上のスイッチを On にします。** 追加直後に Off の場合があります。Off はバイパスなので、原音が通ります。旧版の **Voice Filter Gain Test** も原音が通る別のプラグインです。
4. 線をたどり、**Recorder に入る線は Voice Filter からの1本だけ**と確認します。既存の線の上にブロックを重ねても、入力と Recorder の直結が残ることがあります。ブロックを少し動かして接続を確認してください。
5. 自動接続でうまくいかない場合は **Info → Automatic Connections** を Off にし、右下の **Edit Connections** を開きます。直通線を選んで ⌘Delete で外し、各ブロックの右の「＋」から次のブロックの左端へドラッグして上図の2本だけをつなぎ、**Stop Editing** で終了します。[Audio Hijack マニュアルの Manual Connections](https://www.rogueamoeba.com/support/manuals/audiohijack/?print=true)

## 5. 録音して確かめる

1. **Run** を押し、ウインドウ下部が **48.0 kHz** になっているか確認します。Voice Filter を開き、最初は **Batch 160 ms** のまま、**Status** が **Separating** になるのを待ちます。停止中は登録前の表示になることがあります。
2. 普段の声、小さな返事、数秒の無言を順に録音します。次に、同意を得た背景話者の声だけ、その人と同時に話す区間も試します。
3. **Stop** を押し、**Recordings** から録音を再生します。自分の言葉の始まりや語尾が残るか、背景の発話が聞き取れないかを確認してください。

### 分離音声を出せないときの設定（v0.0.2 から）

Voice Filter ブロックを On にしたまま、プラグイン内の **Raw Fallback** を設定します。v0.0.1 にはこのスイッチはありません。

- **Off（既定）** では分離音声を出せるまで無音になります。
- **On** では起動直後、Batch の変更中、登録の失敗時や推論が止まったときも、周囲の会話を含む原音が通ります。Status は `Raw: preparing` などと表示されます。

登録 WAV の変更を検出すると以前の分離音声が止まり、Off なら無音、On なら現在の原音に切り替わります。分離が再開すると、どちらの設定でも分離音声だけが出ます。

Batch は一度に処理する長さです。既定の 160 ms では分離音声が約 402 ms 遅れます。原音にはこの遅延がないため、切り替え時に音が飛んだり重複したりすることがあります。[設定ごとの遅延](../README.md#操作と遅延)も確認してください。

**Separating は処理中という意味です。** 背景音や話し始めの音が残ることがあります。ブロックの Off、読み込み失敗、別のマイクへの切り替えでは原音が届くおそれがあります。確実に送信を止めるには会議アプリ側でミュートしてください。会議での長時間動作は未確認です。

## 困ったとき

| 症状 | 確認すること |
| --- | --- |
| 一覧に出ない | 手順2の配置先直下に `.component` があるか確認します。親フォルダごと置いていないか、二重に置いていないか、署名検証と auval が通るかを確認し、Audio Hijack を ⌘Q で終了して起動し直します。 |
| 署名検証や auval が失敗する | 自分の Apple Silicon Mac で再ビルドし、完成品を丸ごと入れ直します。macOS のセキュリティ設定は無効にしないでください。 |
| 実行中も Not enrolled | `my_voice.wav` の場所と拡張子を確認します。`.wav.wav` やシンボリックリンクを避け、読み取り可能なファイルを置きます。 |
| Muted: WAV | 形式、長さ、無音、破損、読み取り権限を確認します。 |
| Muted: model | `local.` から完成品を入れ直します。モデルを手動で書き換えると署名やハッシュの検証に失敗します。 |
| Muted: rate | セッションを停止し、Info で 48.0 kHz を選び直して再開します。 |
| Preparing が続く、Muted: engine / audio | 他の重い処理を止め、Batch を既定値に戻してセッションを再開します。改善しない場合は使用を中止します。 |
| 意図せず原音が聞こえる | すぐに停止します。Raw Fallback が Off か、Voice Filter ブロックが On か、直通線や他の出力経路がないかを確認します。 |

## 更新と取り外し

- **声を変える**ときは、セッションを停止して登録 WAV を差し替え、再開します。再ビルドは不要です。
- **AU を更新する**ときは、Audio Hijack を終了し、旧版を両方の Components フォルダの外に退避してから手順2を繰り返します。再開前に On と配線を再確認します。
- **取り外す**ときは、セッションを停止し、入力から出力への直通線ができないよう出力も外してから、Audio Hijack を終了します。自分で配置した `Voice Filter.component` を Components の外に移します。登録 WAV や試験録音は別に残ります。
