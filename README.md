# home-link

住まいの機器を、名前とlabelで記録するサービスです。
照明とスマートプラグにlabel（「ambient」「work」など）を付け、labelごとにON・OFF・切り替え、
明るさと色温度の自動調整への連動、ONの間の明るさの固定ができます。
エアコンの自動運転・明るさと色温度の自動調整・毎日の時刻でのON/OFF・複数ステップの操作は、1つのYAML設定ファイルで定義します。
機器とlabelの管理（名前の変更、labelの作成と割り当て、自動調光連動・固定の値、台帳からの削除）は、
home-linkのサーバーが出すWebの管理画面で行います。labelの操作と設定は、APIのほかMCP（AIエージェント向けの道具）からも行えます。
スマートプラグなど照明以外のMatterの機器は、1台ずつ入り切りもできます。
SwitchBot CO2センサー（温湿度計）の温度・湿度・CO2を、サーバーのBluetoothで受けて画面とAPIで示します。
Matterの温湿度計（Aqara Climate Sensor W100など）は台帳に入れると、温度・湿度・電池を画面とAPIで示します。
Matterのエアコン（Room Air Conditioner）へは、同じlabelの温湿度計（台帳の温湿度計か、SwitchBotの温度計）の室温と設定ファイルの条件から、home-linkが運転モードと設定温度を送ります。
長く家を空けるときは、ホーム画面のボタンで切り、帰る前に入れ直せます。
「おやすみ」「おはよう」「外出」「帰宅」のような操作は、labelの入り切り・玄関の施錠と解錠・PCのスリープ・HTTPの要求を順に並べて設定ファイルに書き、ホーム画面のボタン・管理画面・API・MCPから実行できます（下の「[操作](#操作)」）。
「帰宅」は、登録した電話が自宅の近くに着くのを待ってから解錠する、という書き方ができます。
PCは、自分からhome-linkへWebSocketでつないでおくと、home-linkの画面・API・MCPからスリープと復帰の命令を受けられます（下の「PC」）。
玄関のSESAME 5なども、ホーム画面のボタン1つで家の外から解錠・施錠できます（CANDY HOUSEのWeb API経由）。
機器に印刷されたMatterのQRコードをAndroidアプリで読み取り、名前とlabelを付けて登録します。
QRコードが無い機器は、印字された11桁の数字（Matterの手動ペアリングコード）を入力して登録します。
新しいWi-FiとThreadの機器（Aqara T2など）は、電話のBluetoothで直接つなぎ、家のWi-FiかThread網とmatterjs-serverへ入れてから台帳に登録できます。
登録した内容は、自宅サーバーで動くhome-linkのAPIがSQLiteに保存します。
機器自身の識別子（ベンダー名とシリアル番号、Wi-Fi機器はMACアドレス）も保存でき、
Matterのcontroller（[matterjs-server](https://github.com/matter-js/matterjs-server)）を作り直しても、
台帳の機器が今どのnodeにいるかを識別子から引き直します。

構成は、Rust（axum）のAPIサーバーと、それに組み込んだSvelteのWebの管理画面、Kotlinで作ったAndroidアプリです。
照明とプラグはlabelの単位で操作します（下の「label」）。
機器の種類（照明・プラグ・エアコン・温湿度計・その他）は、Matterのdevice typeからhome-linkが求めます。
プラグは、そのプラグを入れたlabelの操作と、1台ずつの入り切りでだけ切り替わります。
照明の全部オン・全部オフと自動調整は、冷蔵庫などをつないだプラグを切りません。
Matterの機器登録（commissioning）はmatterjs-serverが行い、home-linkのアプリは電話のBluetoothを貸すだけです。

## 公開範囲と認証

APIに認証はありません。家庭LANやVPNなど、信頼できる経路にだけ公開してください。
Webの管理画面（`/`）とMCP（`/mcp`）もAPIと同じポートにあり、同じく認証はありません。
インターネットへ直接公開しないでください。
MatterのQRコードと手動ペアリングコードには、機器のsetup passcodeが含まれます。
そのためコードの全文は機器1台の取得APIだけが返し、一覧APIとログには出しません。

解錠と施錠のAPI（`POST /api/door/unlock`・`/lock`）も、ほかのAPIと同じく送信元を問わず受け付けます。
APIに届く経路にいる機器なら、どれからでも玄関を開けられます。公開する範囲はこれを踏まえて決めてください。
CANDY HOUSEのAPIキーとSESAMEの秘密鍵は、データベース・ログ・応答には出しません。

PCがつなぐ口（`GET /api/pcs/connect`）も、送信元を問わず受け付けます。
同じ名前で後からつないだ側が前の接続に取って代わるため、APIに届く機器なら、PCを名乗ってスリープと復帰の命令を受け取れます。

機器に渡すWi-FiのSSIDとパスワードは、home-linkのデータベースに平文で保存します。
データベースファイルとそのバックアップ（R2などへのコピーを含む）には、Wi-Fiのパスワードが入ります。
APIはパスワードを書き込むだけで、一覧・応答・ログには出しません。
matterjs-serverへは登録と差し替えのときだけ渡します。終わったら、matterjs-serverが保存した分を `remove_wifi_credentials` で消します。

## サーバーの起動

[リリース](https://github.com/miyabisun/home-link/releases/latest)ごとに、
Linux（x86_64）の単一バイナリ `home-link-linux-x86_64` とチェックサム `home-link-linux-x86_64.sha256` を公開しています。

```sh
curl -fsSLO https://github.com/miyabisun/home-link/releases/latest/download/home-link-linux-x86_64
curl -fsSLO https://github.com/miyabisun/home-link/releases/latest/download/home-link-linux-x86_64.sha256
sha256sum -c home-link-linux-x86_64.sha256
chmod +x home-link-linux-x86_64

./home-link-linux-x86_64 --check ./home-link.yaml
PORT=5011 DATABASE_PATH=./home-link.db ./home-link-linux-x86_64 ./home-link.yaml
curl http://127.0.0.1:5011/healthz
```

`ok` が返れば起動しています。
2行目からは、ずっと動かす処理（照明の見張り・10分ごとの調整・1分ごとのlabelの予定、温度計の受信）が1行ずつ、
`every_minute running restarts=0` の形で続きます。処理が異常終了（panic）したときは、1秒後に起こし直してログに `task panicked` を残し、
`restarts` と最後の時刻 `last_panic` で示します。処理が終わってしまったときは、1行目が `stopped` になり503を返します。

主なオプションは次のとおりです。

- `home-link <config.yaml>`: 指定したYAML設定ファイルを読み込んで起動します（`CONFIG_PATH` 環境変数でも指定できます。引数が優先されます）。設定ファイルを渡さないときは、自動運転・自動調光・スケジュール・操作がすべて無効（空）で起動します。
- `home-link --check <config.yaml>`: 設定ファイルの構文と内容を検査して終了します（問題がなければ終了コード0）。
- `home-link --version`: 版を表示して終了します。

設定ファイルを書き換えた後は、`SIGHUP`（`kill -HUP <pid>` または `systemctl --user reload home-link`）か `POST /api/reload` で再起動せずに読み直せます。
読めないYAMLや範囲外の値があるときはエラーを残し、前の設定のまま動き続けます。

| 環境変数 | 既定値 | 内容 |
| --- | --- | --- |
| `PORT` | `3000` | 待ち受けるTCPポート。1〜65535の10進数で、不正な値では起動しません。 |
| `DATABASE_PATH` | `home-link.db` | SQLiteデータベースのファイル。無ければ作成します。 |
| `CONFIG_PATH` | なし | 起動時に読むYAML設定ファイルのパス。コマンド引数でパスを渡した場合は引数が優先されます。 |
| `LOG_LEVEL` | `info` | `off`・`error`・`warn`・`info`・`debug`・`trace` のいずれか。 |
| `MATTER_SERVER_URL` | なし | matterjs-serverのWebSocket API（例: `ws://127.0.0.1:5580/ws`）。未設定なら状態API・照明API・機器のBluetooth登録は503を返します。 |
| `SESAME_API_KEY` | なし | CANDY HOUSEのWeb APIのAPIキー（[CANDY HOUSEのパートナー向けページ](https://partners.candyhouse.co/)で発行）。 |
| `SESAME_UUID` | なし | 解錠するSESAMEのUUID（SESAMEアプリの機器の画面にあります）。 |
| `SESAME_SECRET_KEY` | なし | SESAMEの秘密鍵（32桁の16進数）。SESAMEアプリで共有する鍵のQRコードを上のページで読み取ると得られます。 |
| `SWITCHBOT_METER_ADDRESS` | なし | 受信するSwitchBot CO2センサー（W4900010）のBluetoothアドレス（例: `AA:BB:CC:DD:EE:01`）。未設定なら受信しません。 |
| `BLUETOOTH_ADAPTER` | 最初のアダプタ | 温度計の受信と登録が外れた照明探しで使うBluetoothアダプタのアドレス（例: `AA:BB:CC:DD:EE:FF`）または名前（例: `hci0`）。アドレスで指定すると、抜き差しで `hci` の番号が変わっても同じアダプタを使い、無い間は他のアダプタを使わずに待ちます。 |
| `REJOIN_BLUETOOTH_ADAPTER` | `BLUETOOTH_ADAPTER`（未設定なら最初のアダプタ） | 登録が外れた照明をBluetoothで探し、登録し直すアダプタのアドレス（例: `AA:BB:CC:DD:EE:FF`）または名前（例: `hci1`）。温度計と分けるときや、照明の届く位置に2台目を置くときに設定します。 |
| `MATTER_BLE_PROXY_URL` | `MATTER_SERVER_URL` の `/ws` を `/ble` にしたもの | 登録し直しで使う、matterjs-serverのBLE Proxy。matterjs-serverは `--ble-proxy` で起動しておきます。 |
| `GSI_URL` | `https://msearch.gsi.go.jp/address-search/AddressSearch` | 住所から座標を引く国土地理院の住所検索API。試験で差し替えるときだけ設定します。 |
| `OPEN_METEO_URL` | `https://api.open-meteo.com/v1/forecast` | 外気温を取るOpen-MeteoのAPI。試験で差し替えるときだけ設定します。 |

`SESAME_` の3つは、解錠と施錠のAPIだけが使います。どれかが無いか形式が違うと、この2つは503 `sesame_not_configured` を返し、ほかの機能はそのまま動きます。
SESAMEはWi-Fiモジュールでインターネットにつながっている必要があります。
CANDY HOUSE・国土地理院・Open-Meteoへの要求は、どれも最新の安定版ChromeのUser-Agentで送り、10秒で打ち切ります。

温度計は、センサーが流し続けるBluetoothの広告を、接続せずにホストのBlueZ（システムのD-Bus）から直接受けます。
BluetoothのアダプタはBlueZが扱います。

- 受けた値は5分間だけ今の値として扱い、それより古い値は返しません（受けた時刻は残します）。
- アダプタが外れたり、BlueZやD-Busに届かなかったりしても、ほかの機能はそのまま動き、1分ごとに受信をやり直します。
  D-Busへの接続とBlueZへの各呼び出しは5秒で打ち切るので、BlueZが応答しなくなっても受信が黙って止まりません。
- 機器の登録（`POST /api/commission` など）の間は受信を止め、BluetoothをBLE Proxyに譲ります。終わると受信に戻ります。
  登録が外れた照明をhome-linkが登録し直す間も、同じアダプタなら受信を止めます。1回は最長3分で、次の登録し直しまで1分以上は受信に戻すので、温度計の値（5分有効）が途切れません。
- 15分以上受けていないときと、電池が20%未満のときは、管理画面の要対応に示します（下の「要対応」）。
- 起動時のログは温度計が設定されたことだけを示し、アドレスの値は出しません。

### 設定ファイル（YAML）

自動運転・調光カーブ・毎日のスケジュール・操作は1つのYAMLファイル（最大64KiB）にまとめます。
どのセクションも省略でき、省略した自動化は動きません。不明なキーや範囲外の値があるファイルは起動時・`--check`・再読み込み時に拒否します。

```yaml
aircon:
  default:
    cool_above: 25.0
    cool_to: 25
    stop_below: 22.0
    heat_below: 15.0
    heat_to: 20
    heat_until: 22.0
  bedroom:
    cool_above: 26.5
    cool_to: 26
  guest: {} # 空にすると、そのlabelのエアコンは自動運転しない

lights:
  - at: "00:00"
    level: 26
    kelvin: 2700
    hold: true
  - at: sunrise
    earliest: "05:00"
    percent: 20
    kelvin: 2700
  - at: "10:00"
    percent: 80
    kelvin: 5000
  - at: sunset
    percent: 80
    kelvin: 5000
  - at: "22:00"
    percent: 20
    kelvin: 2700
    hold: true

schedules:
  - at: "00:00"
    on: razor
  - at: "05:00"
    off: razor

scenes:
  おやすみ:
    - off: room
    - door: lock
  帰宅:
    - on: 空調
    - near: 100
      wait: 30
    - door: unlock
    - on: room
```

| トップレベルキー | 内容 |
| --- | --- |
| `aircon` | `default` またはlabel名ごとのエアコン自動運転ルール。label名の一致が `default` より優先され、`{}` で明示的に無効化できます |
| `lights` | 1日の明るさと色温度のキーフレーム配列（Asia/Tokyo）。`at`（`"HH:MM"`・`sunrise`・`sunset`）、`earliest`/`latest`（日の出・日の入りの下限・上限）、`level`（1〜254）か `percent`（1〜100）、`kelvin`（1000〜10000）、`hold`（`true` なら次の点まで一定に保つ。省略時は線形補間） |
| `schedules` | 毎日のlabel ON/OFF予定（Asia/Tokyo）。`at`（`"HH:MM"`）と `on` か `off`（label名）の配列 |
| `scenes` | 名前ごとの複数ステップ操作。詳細は下の「[操作](#操作)」 |

### ログ

要求ごとに、応答の後で `info` の1行を残します。

```text
request method=POST path=/api/labels/1/on peer=100.64.0.5 status=200 ms=41
```

クエリと本文は含めません。コンテナのヘルスチェックが叩く `/healthz` だけは `debug` です。
機器が命令を受け付けなかったときは、機器ごとに `warn` の1行を残します。

```text
device missed what="switch" node_id=5 endpoint=1 reason="server_error" details="Node 5 is not connected"
```

命令に1つも答えが無いときは、`warn` の1行を残します（`matterjs-server answered none of the commands`）。

照明の見張りは、状態が変わったときだけ照明ごとに `info` の1行を残します（毎分の確かめで変わらなければ書きません）。

```text
light down name="玄関" node_id=5 endpoint=1 network="wifi" found_by="unavailable"
light reconnect asked name="玄関" node_id=5 endpoint=1
light reconnect done name="玄関" node_id=5 endpoint=1 result="accepted"
light ping name="玄関" node_id=5 endpoint=1 reachable="no"
light back name="玄関" node_id=5 endpoint=1 down_s=420 reconnects=1
```

matterjs-serverに届かなくなったときは `warn` の `matterjs-server out of reach`、戻ったときは `info` の `matterjs-server back` です。

### 照明の接続の見張り

`MATTER_SERVER_URL` を設定すると、home-linkは照明（無視の照明を除く）と通信できるかを1分ごとに確かめます。
照明を操作しないときも確かめるので、外出中に切れた照明をつなぎ直し、帰宅より前に管理画面で確かめられます。
home-linkは外へ知らせを送りません。userの操作が要る状態は、管理画面の最初の画面の上部に示します（下の「要対応」）。

- 毎分、matterjs-serverが各照明を `available`（ブリッジ配下はブリッジが届くか）としているかを読みます。
- 5分ごとに、各照明のOn/Offを実際に読みます（照明ごとに5秒まで、全台へ同時に）。`available` のまま答えなくなった照明を見つけるためです。
  答えなかった照明は、次の分にもう一度読みます。
- `available` でない照明と、読み取りに2回続けて答えない照明は、切れたと数えます。
  切れた照明は、matterjs-serverに `interview_node`（nodeの全体を新しいsessionで読み直す）を送ってつなぎ直させます。照明を入り切りする命令や明るさ・色の命令は送りません。
  同じ照明へのつなぎ直しは10分に1回まで、1回の確かめで送るのは3台までです（待っている時間の長い照明から送ります）。Wi-Fiの照明は、同時に `ping_node` で、matterjs-serverの動く場所から照明のアドレスにpingが届くか（網の層で届くか）を確かめます。
- つなぎ直しを3回しても戻らない照明は、要対応に壁のスイッチで電源を入れ直す案内を示します。戻れば消えます。
- matterjs-serverに5分以上届かないときは、照明ごとではなく、matterjs-serverが届かないことを要対応に示します。その間は照明を判断しません。
  matterjs-serverの再起動はhome-linkでは行いません。
- home-linkを起動し直しても、続いている区間を引き継ぎます。

#### 登録が外れた照明

台帳の照明のうち、一度つながった（製造番号で見つかった）のにmatterjs-serverが持たなくなったものは、登録が外れています（Matterのfabricからの離脱）。
電球が自分からLeaveを送ると、電球はfabricの鍵を消し、matterjs-serverはそのnodeを消します。つなぎ直しでは戻らないため、home-linkは保存したコードで登録し直します。

- 外れた時刻は、matterjs-serverが送るnodeの削除（`start_listening` の `node_removed`）を受けた時刻です。受けていなければ、毎分の確かめで見つけた時刻を使います。
- 外れた照明がある間、home-linkはホストのBluetooth（BlueZ）で、登録を待つMatterの広告（サービス `0xFFF6`）を探し続けます。
  応答が無い（`down`）台帳の照明でコードが保存されているものも同じように待ち受け、電源の入り切り等でリセットされて広告を出したときは自動で登録し直します（広告が聞こえない間は `no_advert` や要対応を出しません）。
  台帳のコードの識別子（discriminator。QRコードなら12ビットと製品、手動のコードなら上位4ビット）が合う広告を聞いたら、すぐにそのコードで登録し直します。
  home-link自身がmatterjs-serverのBLE Proxy（`MATTER_BLE_PROXY_URL`）のclientになり、電話のアプリと同じ役を務めます。電話のアプリでの登録もそのまま使えます。
  BlueZにはUUIDで絞らずにdiscoveryを頼み、聞いた広告からhome-linkが選びます。BlueZ 5.87は、UUIDを指定したdiscoveryの最中に広告を受けると落ちるためです（[bluez#2282](https://github.com/bluez/bluez/issues/2282)）。
  BlueZが起動し直したときや、アダプタが抜き差し・resetされたときは、探し直します。登録し直しを1回試すたびに、アダプタを開き直します。
  探している間も、使っているアダプタがBlueZから消えたら、今のアダプタ（`REJOIN_BLUETOOTH_ADAPTER`、`BLUETOOTH_ADAPTER`、無ければ最初のもの）で開き直します。BlueZからの消えた通知を受け損ねても、5秒ごとの確かめで気づきます。
  探している照明の広告を60秒聞かなければ、原因を問わず開き直し、BlueZが既に知る広告も読み直します。開き直したときは、ログに `rejoin: adapter opened again`（`adapter`・`previous`・`why`）を1行書きます。
  照明とBluetoothでつないでいる間は、discoveryを止めます。UB500（RTL8761BU）は、つないだまま探すと応答しなくなり、resetされるためです。
- 登録し直した照明は台帳の同じ行（名前・label）へ戻ります。外れてから戻るまでの区間は履歴に残ります。
- 失敗したら30秒から倍々に最長3分おきに試し直します。コードを受け付けなかったときは10分おきです。広告が出ない間も探し続け、壁のスイッチで電源を入れ直して広告が出れば、その時点で戻します。
- 登録し直しの途中でアダプタがBlueZから消えたら、その試みをすぐ終えます（`adapter_lost`）。ログの `rejoin: not commissioned` に `reason="adapter_lost"` とアダプタの名前を書きます。
  2回続けて消えたら、次の試みまで30分空けます。試みのたびにUB500がresetされる場合に、温度計の受信を守るためです。空けている間は、管理画面に次に試す時刻を示します。
- 戻らない理由は、`no_advert`（登録を待っていない）・`connect_failed`（つながらない）・`wrong_code`（コードが合わない）・`no_code`（コードがない）・`no_bluetooth`（Bluetoothが使えない）・`adapter_lost`（登録し直しの途中でBluetoothが途切れた）に分けます。
  userの取る操作がある理由（`no_advert` は電源の入れ直し、`wrong_code`・`no_code` はアプリでの登録し直し）が5分続いたら、要対応に示します。
  `connect_failed`・`no_bluetooth`・`adapter_lost` は、home-linkが試し続けるだけなので要対応に出しません。照明の接続の画面には、全ての理由と試した回数、延ばした次の試みの時刻を示します。
- 14日の履歴で同じ照明が何度外れたかを数え、2回目からは回数と前回の時刻を管理画面に示します（交換の判断の材料）。
- 外れた時の手がかりとして、最後のSoftware Version（`0/40/10`）、Threadなら最後の親（RLOC16）を履歴に残し、警告のログを1行書きます（時刻はUTC）。
- 最後に照明以外の種類（プラグなど）だった機器は見張りません。無視の機器も見張りません。無視はuserが台帳で付けるもので、home-linkは付けません。

| API | 内容 |
| --- | --- |
| `GET /api/lights/watch` | 今の状態。`server_reachable`（最後の確かめでmatterjs-serverに届いたか）、`server_since`、`server_outage`、`wifi_all_down`（見張るWi-Fiの照明が1台以上あり、全て切れている。登録が外れた照明は数えません）、照明ごとの `connected`・`state`（`connected`・`down`・`left_fabric`）・`device_id`（台帳の行）・`since`（つながった、または切れた時刻）・`last_answer`（最後に読み取りに答えた時刻）・`outage`。登録が外れた照明は `node_id`・`endpoint`・`network` がnullで、最後の網は `outage` にあります |
| `GET /api/lights/outages` | 14日分の、照明とmatterjs-serverがつながらなかった区間。古い順。`since`（その時刻より後に続いていた区間）、`node_id` と `endpoint`（1台の照明）で絞れます |
| `GET /api/lights/connected?at=<Unix秒>` | その時刻の分の確かめで、照明ごとにつながっていたか（`connected`・`state`・`device_id`）。確かめた記録が無い時刻は404 `not_checked` |
| `DELETE /api/lights/nodes/{node_id}` | 台帳に無い照明の、matterjs-serverの登録（node）を消します。画面「照明の接続」の「登録を消す」が使います | 404 `node_not_found`、409 `device_in_ledger`（台帳の機器は `DELETE /api/devices/{id}` で消します）、502 `matter_server_unreachable`・`node_not_removed`、503 `matter_server_not_configured` |
| `GET /api/attention` | 今、userの操作が要る状態の一覧 `items`（下の「要対応」） |

区間は `started_at`・`ended_at`（続いていればnull）・`network`・`found_by`（`unavailable`・`no_answer`・`left_fabric`・matterjs-serverの `unreachable`）・`reconnects`・`reconnect_result`（`accepted` か失敗の理由）・`reachable`（pingが届いたか）を持ちます。
登録が外れた照明の区間は、`device_id`・`left_at`・`left_by`（`event`・`check`・`unknown`）・`labels`・`serial_number`・`software_version`・`thread_parent` と、
登録し直しの `rejoin_attempts`・`rejoin_reason`・`rejoined` と、14日の `leaves`（この回を含む回数）・`previous_left_at` も持ちます。
`GET /api/lights/watch` の `outage` では、`rejoin`（`attempts`・`attempted_at`・`reason`・`reason_since`・`advert_at`・`rejoined`・`adapter_losses`（続けてアダプタが消えた試みの数）・`slowed_until`（延ばした次の試みの時刻、延ばしていなければnull））と `leaves`（`count`・`previous_at`）の形です。
応答が無いまま登録が外れた照明は、切れた時からの区間に `left_at` が付きます。
時刻はUnix秒です。

```sh
curl http://home-link.example:5011/api/lights/watch
# {"checked_at":1792941300,"server_reachable":true,"server_since":1792940400,"server_outage":null,"wifi_all_down":false,
#  "lights":[{"node_id":5,"endpoint":1,"name":"玄関","network":"wifi","connected":false,"since":1792940460,"last_answer":1792940400,
#             "outage":{"node_id":5,"endpoint":1,"name":"玄関","network":"wifi","started_at":1792940460,"ended_at":null,"found_by":"unavailable",
#                       "reconnects":1,"reconnect_result":"accepted","reachable":false}},…]}
```

#### 要対応

`GET /api/attention` は、今userの操作が要る状態を `{"items": [...]}` で返します。各項目は `kind` で分かれます。続いている間だけ並び、直れば消えます。

| `kind` | いつ | 項目 |
| --- | --- | --- |
| `server_down` | matterjs-serverに5分以上届かない | `since` |
| `power_cycle` | つなぎ直しを3回しても戻らない照明 | `name`・`device_id`・`since` |
| `left_fabric` | 登録が外れた照明で、userの取る操作がある理由が5分続いた | `name`・`device_id`・`left_at`・`left_by`・`reason` |
| `meter_lost` | 温度計を15分以上受けていない | `since`・`trouble`（`no_bluetooth`・`no_adapter`・`adapter_down`・`meter_silent`）・`battery`（最後の電池） |
| `meter_battery` | 温度計の電池が20%未満（受けている間） | `battery` |

## Webの管理画面

サーバーのポートをブラウザで開きます。上の例なら `http://127.0.0.1:5011/`、家のLANやVPN（tailnetなど）の出先からは
サーバーに届く名前で `http://home-link.example:5011/` のように開きます。画面はサーバーのbinaryに組み込まれていて、別に配置するものはありません。

| 画面 | できること |
| --- | --- |
| 機器（最初の画面） | 台帳の機器の一覧。名前、付いているlabel、入っているプラグと、未接続・登録が外れた・応答なし・無視の機器はその状態を示します。選ぶと機器の画面を開きます。要対応があれば一覧の上に1行ずつ、何が・いつから・取る操作を示し、選ぶと照明の接続か温度計の画面を開きます |
| 機器の画面 | 名前の変更、labelの割り当て（チェックで付け外し）、無視の設定、プラグの入り切り、台帳からの削除（確認してから） |
| ラベル（右上のメニュー） | labelの一覧と作成。一覧は固定・自動調光の別、機器の台数、入っているかを示します。名前を入れて「追加」で作り、そのlabelの画面を開きます |
| labelの画面 | 名前の変更、入り切り、調光（なし・自動調光・固定）、固定の明るさ（%）と色温度（K）、設定ファイルにある毎日の予定の表示、機器の割り当て、削除（確認してから） |
| 温度計（右上のメニュー） | 台帳の温湿度計ごとの温度・湿度・電池（名前から機器の画面へ。応答なし・自動運転の切も示します）と、SwitchBotの温度計の温度・湿度・CO2・電池と受けた時刻。SwitchBotの温度計は鉛筆のボタンで名前を付けられ、「自動運転」を開くと、エアコンを動かすかの入・切とlabelを選べます。受信が途絶えたときは、最後に受けた時刻だけを示します。温度計の要対応を上部に示します |
| 照明の接続（右上のメニュー） | 照明ごとに、いつからつながっているかと最後に答えた時刻、切れている照明はいつからか・つなぎ直した回数・網の層で届くか。登録が外れた照明は「登録が外れた」といつから、自動で登録し直していること、戻らない理由・試した回数・14日で何回目かを示します。matterjs-serverに届かないときと、照明の要対応は画面の上部に示します。「14日の履歴」を開くとつながらなかった区間を新しい順に並べます。台帳の照明を選ぶと機器の画面（名前・label・削除）を開きます。台帳に無い照明（製品名で出ます）にはごみ箱のボタンがあり、確認してmatterjs-serverの登録を消します |
| PC（右上のメニュー） | home-linkにつながっているPCの一覧。ボタンはPCの状態（「動作中」「スリープ中」）を示し、押すとスリープと復帰を切り替えます。状態を知らせないPCには「スリープ」「復帰」の2つを出します。PCが受け付けなかったときと、つながっていないときは理由を画面の上部に示します |
| 操作（右上のメニュー） | 操作（「おやすみ」「帰宅」など）ごとのステップと「実行」。結果は操作の下に示し、失敗したステップはその理由を示します。電話の位置を待つステップでは止まり、続きは電話のウィジェットから実行します。「設定ファイル」を開くと読み込み中のYAMLを確認できます。登録した電話の一覧と削除、自宅の位置が登録済みかと削除もここにあります |
| エアコン（右上のメニュー） | 外気温とその時刻。エアコンごとに、動かす温湿度計の名前と室温・湿度、今の運転（「冷房 25℃」「切」など）、直近の判断の理由。「設定」に家の住所の登録 |

変えた値はその場でAPIへ送り、保存ボタンはありません。値の誤りはその入力の下に、サーバーが受け付けなかった理由は画面の上部に示します。
テーマは右上のメニューの「テーマ設定」で、自動（OSに従う）・ライト・ダークから選べます。
機器の登録（QRコードの読み取りとBluetoothでの接続）は、電話のカメラとBluetoothを使うため、Androidアプリで行います。

## Androidアプリ

Android 16以降の端末で動きます。
アプリの画面は機器の登録だけを受け持ちます。機器とlabelの管理は上の「Webの管理画面」で行い、labelの入り切りはウィジェットで行います。
画面の上のヘッダーの右端のメニューから「接続先の設定」を開きます。
0.1.39までのアプリは0.1.40で無くなった部屋のAPIを読むため、起動すると接続できないと示します。この版へ更新してください。
接続先（home-linkのURLと、Bluetoothでの登録に使うmatterjs-serverのBLE ProxyのURL）は、アプリに埋め込まず端末に保存します。
家の外から使うなら、電話から届くURL（VPNの中だけで引ける名前など）を設定します。
QRの読み取りにはGoogle Playサービスのコードスキャナーを使うため、カメラの権限は求めません。
位置情報の許可は、次の2つのために求めます。接続先の設定の画面で機器に渡すWi-Fiを追加するときに、今つながっているWi-FiのSSIDを読むため。「この電話の位置」の画面で電話を登録し、[操作](#操作を実行するおやすみ帰宅など)が自宅の近くに着くのを待つあいだ位置を読むため。許可は「アプリの使用時のみ」で足ります。

[リリース](https://github.com/miyabisun/home-link/releases/latest)のAssetsから
`home-link-vX.Y.Z.apk` をダウンロードし、端末で開いてインストールします。
APKは開発用のdebug署名です。PCからADBで導入する方法と、ファイルの検証方法は
[開発ガイド](docs/development.md#adbでのインストール)を参照してください。

### 接続先を設定する

接続先が未設定のあいだ、アプリは何も送らず、画面の上部に「接続先が未設定です」と示します。
設定ファイルを読めないとき、「キー: 値」の形でない行があるとき、home-linkのURLがURLの形でないときは、未設定とは分けてそう示します。
その横の「接続先を設定」か、ヘッダーの右端のメニューの「接続先の設定」を押し、URLを入れて「保存」を押します。
URLの形が正しくないと保存しません。保存した接続先は、アプリとウィジェットの次の要求から使われます。
「予備のURL」には、同じhome-linkへの別の道（家のLANのアドレスなど）を1行に1つ入れられます。空でかまいません。
Android 17では、家のLANのアドレス（`192.168.x.x`・`10.x.x.x` などや `.local` の名前）へ送るために、付近のデバイスへの接続の許可が要ります。
保存のときに求めます。下のADBで接続先を入れたときなど許可が無いあいだは、アプリの画面の上部に「LANへの接続を許可」が出ます。
接続先がLANのアドレスだけなら、ウィジェットは「LAN未許可」と示し、押すとアプリを開いて許可を求めます。
許可が無いあいだはLANのアドレスへ送らず、ほかのURLだけへ送ります。

設定は、端末の次のYAMLファイルに保存します。PCからADBで書き込むこともできます（root不要）。

```text
/sdcard/Android/data/dev.miyabisun.homelink/files/home-link.yaml
```

```yaml
home_link_url: "http://home-link.example:5011"
home_link_fallback_urls: ["http://192.168.1.10:5011"]
ble_proxy_url: "ws://192.0.2.10:5580/ble"
```

| キー | 内容 |
| --- | --- |
| `home_link_url` | home-linkのURL。`http://` か `https://` で始めます。照明・登録・玄関の要求を送ります |
| `home_link_fallback_urls` | 任意。同じhome-linkの予備のURLの一覧。`["URL", "URL"]` か、キーの下に `- URL` を1行ずつ書きます。URLが1つなら `home_link_fallback_urls: URL` でもかまいません |
| `ble_proxy_url` | matterjs-serverのBLE ProxyのURL。`ws://` か `wss://` で始めます。Bluetoothで登録しないなら空でかまいません |

例えば、`home_link_url` にtailnetの名前を、`home_link_fallback_urls` に家のLANのアドレスを書きます。
スマホのVPNがつながっていないときも、家のWi-FiにいればLANのアドレスで届きます。
予備のURLが無い0.1.50までのファイルも、そのまま読めます。

```sh
adb -s DEVICE_SERIAL push home-link.yaml /sdcard/Android/data/dev.miyabisun.homelink/files/home-link.yaml
```

アプリは要求を送るたびにこのファイルを読むので、書き換えた後に再起動は要りません。
先頭のBOM（メモ帳などが付けるもの）は読み飛ばします。「キー: 値」の形でない行があっても、ほかの行の接続先へは送ります。
アプリの保存は一時ファイルに書いてから置き換えるので、書いている途中に読んでも空にはなりません。
アプリを入れ直すとファイルも消えます。

### 要求の送り方

アプリとウィジェットの要求は、次の順で送ります。

1. `home_link_url` へ接続します。1秒で接続できないか、すぐに失敗したときは、予備のURLへも接続を始めます。
   先に接続できた1つへだけ要求を送り、ほかの接続は送る前に止めます。
2. どこにも接続できないときは、回線が出るのを待って接続し直します。押してから15秒まで続けます。
   その間、ボタンは「送信中…」のままです。
3. 要求を送った後に応答が無いときは、送り直しません。切り替えを2回受けると元に戻るためです。

ウィジェットは、押すと短いフォアグラウンドサービスの中から送ります。
データセーバーやバッテリーセーバーで裏の通信が止められていても、モバイル回線から届きます。
このとき、通知欄に送信中の通知が一瞬出る場合もあります。
ウィジェットの状態を読めなかったときは、家のWi-Fiにつながるなど使える回線が出たときに読み直します。

アプリの画面は、台帳・label・Wi-Fiを並べて読み、最初に失敗した理由をすぐに示します。
機器名・ラベルの変更とプラグの入り切りは、画面を回したり閉じたりしても最後まで送り、失敗したら次に開いた画面に示します。

### labelのウィジェットを置く

ホーム画面のウィジェットの一覧から、home-linkの次の4つを置けます。置くときに、送り先のlabelとウィジェットに出す名前を決める画面が開きます。
名前の既定はlabelの名前です。空欄にするとlabelの名前を使います。置いた後も、ウィジェットの長押しの設定から変えられます。

| ウィジェット | 大きさ | 押すと |
| --- | --- | --- |
| オン/オフ | 横2マス | 左の「<名前>オン」でlabelをON、右の「<名前>オフ」でOFF |
| オン | 1マス | labelをON |
| オフ | 1マス | labelをOFF |
| 切り替え | 1マス | labelを切り替え（`/toggle`）。labelがONの間は「<名前>中」とアクセントの面で示します |

例えば、label「work」の切り替えに「仕事」、label「game」の切り替えに「ゲーム」と名前を付けて置きます。
押したボタンの文字は「送信中…」のあと、数秒だけ結果（「オン完了」「オフ完了」と、下の[ボタンの表示](#ボタンの表示)）に変わります。
切り替えは、すべての機器を切り替えられたときは新しい状態をすぐに示します。切り替えの状態は、置いたとき、押した後、操作（「おやすみ」など）のウィジェットを実行した後、30分ごとにhome-linkから読み直します。
切り替えは、ボタンが示していた状態から切り替えます。「<名前>中」と示していれば切り、そうでなければONにします。
操作やスケジュール、別の端末がlabelを変えた後で表示が古くても、押した結果は表示のとおりになります。状態が不明の表示のときは、home-linkの状態で決めます。
状態を読めないときは前の状態を残し、まだ一度も読めていないときや、押した結果が分からないときは「?」のアイコンで示します。

0.1.37までの照明のウィジェット（照明オン・照明オフ・仕事・作業）は、アプリを更新するとホーム画面から消えます。上のウィジェットを置き直してください。

### エアコンをまとめて入り切りする

エアコンは、照明やプラグと同じくlabelで入り切りします。
例えば、label「空調」を作ってエアコンをすべて入れ、上のlabelの切り替えのウィジェットを「空調」で置きます。
入はエアコンを前の運転モードと設定温度のまま入れ、切はエアコンを切ります。

切ったエアコンは、入れるまで切のままです。[エアコンの自動運転](#エアコンの自動運転)は、labelか機器の入り切りで切ったエアコンへ命令を送りません。
エアコンの付いたlabelのどれか、または機器の入り切りで入にすると、自動運転が再開します。

0.1.72までのエアコンのウィジェットは、アプリを更新するとホーム画面から消えます。labelの切り替えのウィジェットを置き直してください。

### PCをスリープ・復帰させる

ホーム画面のウィジェットの一覧から、home-linkの「PC」（1×1マス）を置きます。置くときに、送り先のPCの名前を決める画面が開きます。
home-linkにつながっているPCは一覧から選べます。まだつながっていないPCは、PCがhome-linkに名乗る名前（下の「[PC](#pc)」）を入れて置けます。
PCが複数あるときは、PCごとに置きます。置いた後も、ウィジェットの長押しの設定から変えられます。

押すたびに、PCをスリープさせ、スリープ中なら復帰させます。スリープ中は「スリープ中」とアクセントの面で示します。
状態は、置いたとき、押した後、操作のウィジェットを実行した後、30分ごとにhome-linkから読み直します。PCがhome-linkにつながっていないときと、状態が分からないときは「?」のアイコンで示します。
押すと、PCが答えるまで（最長10秒）「送信中…」を示します。うまくいかなかったときは、数秒だけ[ボタンの表示](#ボタンの表示)の結果を示してから元の表示に戻ります。

### 玄関を解錠・施錠する

ホーム画面のウィジェットの一覧から、home-linkの「玄関の解錠」と「玄関の施錠」（どちらも1×1マス）を置きます。
labelのウィジェットとは別にしてあり、labelのボタンを押し間違えて玄関が開くことはありません。
ボタンを押すと、home-linkを通じてCANDY HOUSEのWeb APIへ解錠または施錠を送ります。
SESAMEアプリの履歴には `home-link` の名前で記録されます。

ボタンの文字は「送信中…」のあと、数秒だけ結果に変わります。CANDY HOUSEが受け付けると「受付済み」です。
扉が開いた・閉まったことの確認ではありません。うまくいかなかったときは、下の[ボタンの表示](#ボタンの表示)を示します。

### 操作を実行する（おやすみ・帰宅など）

操作の中身（どのlabelを入り切りし、玄関をどうするか）は、Webの管理画面の「操作」で確かめ、書き換えます（下の「[操作](#操作)」）。
電話では、次の順に用意します。2と3は、自宅の近くに着くのを待つステップ（`near`）を持つ操作にだけ要ります。

1. ホーム画面のウィジェットの一覧から、home-linkの「操作」（1×1マス）を置きます。置くときに、home-linkに書かれた操作から1つを選ぶ画面が開きます。操作ごとに置き、置いた後もウィジェットの長押しの設定から選び直せます。
2. アプリのメニューの「この電話の位置」で「この電話を登録」を押し、位置情報を「アプリの使用時のみ」「正確」で許可します。待つステップを通すのは、登録した電話の位置だけです。
3. 自宅で、同じ画面の「今いる場所を自宅にする」を押します。測位の精度が50mより粗いときは登録しません。屋外か窓の近くでやり直してください。

ウィジェットを押すと、その操作のステップを上から順に実行し、数秒だけ「完了」か「一部失敗」を示します。
待つステップがある操作は、そこまでを実行してから「待機中」になります。
待機中は電話の位置を読み、自宅から決めた距離に入ると続き（解錠など）を実行して、その場で位置の読み取りをやめます。
待つ時間（既定は30分）を過ぎると「未到着」を示し、続きは実行しません。待機中にもう一度押すと取り消します。

| 表示 | 意味 |
| --- | --- |
| 待機中 | 自宅の近くに着くのを待っています。押すと取り消します |
| 未到着 | 待つ時間のうちに自宅の近くに着かなかったため、続きを実行していません |
| 取り消し | 待機を取り消しました |
| 電話未登録・自宅未登録 | 「この電話の位置」で、電話か自宅の位置が登録されていません |
| 位置未許可・位置オフ | アプリに位置情報が許可されていないか、電話の位置情報がオフです |
| 操作なし | home-linkにその名前の操作がありません。ウィジェットを設定し直してください |

### ボタンの表示

うまくいかなかったとき、ウィジェットのボタンは止まった所を短く示します。読み上げとアプリの画面では、理由と次にすることも文で伝えます。

| 表示 | 止まった所 | 意味 |
| --- | --- | --- |
| 回線なし | スマホ | 15秒待っても、スマホに使える回線がありませんでした |
| 通信制限 | スマホ | スマホの通信制限（データセーバーなど）で送れませんでした |
| 接続先なし | スマホ | アプリに接続先がありません。上の「接続先を設定する」で設定してください |
| 接続不可 | home-linkまで | 名前が引けないか、接続を断られました。接続先の設定と通信を確かめてください |
| 時間切れ | home-linkまで | 15秒以内に接続できませんでした。VPNなどの通信を確かめてください |
| 結果不明 | home-link | 送りましたが、応答がありませんでした。操作が届いたかは分かりません。状態を確かめてから押し直してください |
| 要求拒否 | home-linkの手前 | 間にあるプロキシや認証が要求を断りました（401・403） |
| URL違い | home-linkの手前 | 接続先にこの操作の窓口がありません（404）。URLとhome-linkの版を確かめてください |
| 中継エラー | home-linkの手前 | 手前の中継がエラーを返しました（502〜504）。home-linkが動いているか確かめてください |
| 応答不正 | home-linkの手前 | home-linkではない応答（ログインの画面など）が返りました |
| 照明無応答 | 照明 | home-linkは受けましたが、照明がどれも応答しませんでした |
| 一部無応答 | 照明 | 一部の照明が応答しませんでした |
| 網外れ・一部網外れ | 照明 | labelの照明（全部か一部）が網（fabric）から外れています。アプリで登録し直してください。アプリでは照明の名前を示します |
| 一部失敗・失敗 | 照明 | 照明が切り替えを受け付けませんでした |
| Matter不通・Matter未設定 | home-linkの奥 | home-linkから照明のサーバー（matterjs-server）に届かないか、設定がありません |
| SESAME不通・SESAME未設定・SESAME拒否 | home-linkの奥 | home-linkからCANDY HOUSEに届かない、`SESAME_` の環境変数が無い、またはCANDY HOUSEが受け付けませんでした |
| ラベルなし・機器なし | home-link | labelが無いか、labelに機器がありません |
| PC未接続 | home-link | PCがhome-linkにつながっていません。PCでwindows-linkなどが動いているか確かめてください |
| PC拒否・PC無応答・PC切断 | PC | PCが受け付けなかったか、10秒以内に答えなかったか、送っている途中で接続が切れました |

### 機器を登録してBluetoothでつなぐ

新品や初期化した、ペアリング待ちのMatterの機器（Wi-FiのTapo・BEAMTEC、ThreadのAqara T2など）を、Aqara Homeを使わずに登録できます。
前のルーター向けに設定されて今つながらない機器も、初期化すれば同じ手順で今のWi-Fiへ入れられます。
Zigbeeの機器は対象外です（親機が要るため）。

電話がBluetoothでmatterjs-serverの[BLE Proxy](https://github.com/matter-js/matterjs-server/blob/main/docs/ble-proxy-protocol.md)
（接続先の `ble_proxy_url`）の中継を務め、Matterの手順（暗号化、Wi-FiかThread網の情報の送付、fabricへの参加）はmatterjs-serverが行います。
Wi-FiかThreadかは機器の申告からmatterjs-serverが決めるので、アプリでは選びません。
Thread網の資格情報（dataset）は、matterjs-serverに `set_thread_dataset` で登録したものを使います。
接続するときは電話を家のWi-Fiにつなぎ、機器の近くに置きます。matterjs-serverはBluetoothを有効にして（BLE Proxyを受け付けて）起動しておく必要があります。

1. 初回だけ、機器に渡すWi-Fiをhome-linkに保存します。画面に「機器に渡すWi-Fi」が出ていたら「Wi-Fiを設定」を押し、
   接続先の設定の画面で「Wi-Fiを追加」を押します。今つながっているWi-FiのSSIDが入るので、パスワードを入力して保存します。
   SSIDを読むために、Androidの仕様で位置情報（正確な位置）の許可を求めます。許可しない場合はSSIDを入力します。
   2.4GHzのWi-Fiにしかつながらない機器も多くあります。今のWi-Fiが5GHzなら、追加の画面にそう表示されます。
   Wi-Fiは複数保存でき、セレクトボックスで選んだものを機器に渡します。要らなくなったものは「このWi-Fiを削除」で消せます。
   0.1.31までの版がこの電話に保存したWi-Fiは、更新後の初回起動で一度だけhome-linkへ移し、電話からは消します。
   保存したWi-Fiは、どの電話から接続しても使われます。登録の画面ではWi-Fiを選んだり入力したりしません。
2. 「QRを読み取る」で機器のQRコードを読みます。QRコードが無い機器は「数字で入力」で、機器に印字された11桁の数字を入力します。
   読んだ時点で機器はhome-linkの台帳に入り、その機器の面（コード・接続の状態・機器名・ラベル・「接続」）が開きます。
   台帳にある機器のコードを読むと、新しく入れずにその機器の面を開きます。
   機器名・ラベルは、変えるとすぐhome-linkに送ります。
3. 機器をペアリング待ちにし（BEAMTECは電源のオフ・オンを5回、Aqara T2は1秒間隔で10回くり返します。ほかはメーカーの手順に従います）、「接続」を押します。
   初回は「付近のデバイス」の許可を求めます。Android 17では、家のネットワークにあるmatterjs-serverへの接続もこの許可に含まれます。
   Bluetoothがオフならオンにするよう求めます。

アプリを開くと、台帳のうち接続していない機器が「未接続」に並びます（名前が無い機器は印字されたコードで示します）。
網から外れた機器は「（網から外れた）」を添えて並び、押すと同じ台帳の行のまま登録し直せます。
押した機器は一覧のすぐ上の機器の面に開き、そのまま接続を始めます。
例えば3台の機器のQRコードを先にすべて読んでおき、取り付けてから上から1台ずつ押して接続できます。接続できた機器は一覧から消えます。

接続の進み具合・結果・操作は、すべてその機器の面の中に出ます。
接続中は、機器を探している・接続している・コードと設定を送っている、の段階を表示し、「キャンセル」だけを出します。
「キャンセル」を押すと、Bluetoothの中継を閉じてすぐに接続の前へ戻ります。後から届いた結果は表示しません。
機器が見つからない、コードが違う、Wi-FiやThread網につながらない、時間切れ、matterjs-serverに接続できない、はそれぞれ理由と次にすることを表示します。
接続できなかった機器は面に残り、機器の電源を入れ直して面の「接続」を押せば、アプリの再起動やQRの読み直しをせずに試し直せます。

接続とWi-Fiの移動は、フォアグラウンドサービスの中で最後まで待ちます。通知欄に「機器を登録しています」などと出ます。
待っているあいだに画面を消したり別のアプリへ移ったりしても止まらず、アプリへ戻ると結果が出ます。
接続とWi-Fiの移動は、どちらか1つずつ行います。
途中でアプリが終了したときは、次に開いたときにhome-linkから機器を読み直して結果を示します。
接続はBluetoothの中継が閉じるので終わりません。Wi-Fiの移動はhome-linkが続けるので、終わるまで（最長6分）読み直します。

### プラグを入り切りする

接続済みのプラグのコードを読むと、機器の面の接続の状態の横に入り切りのボタンが出ます。
今の状態（「入」「切」）を示し、押すと反対に切り替えます。機器が応答しないときは「応答なし」と示し、押すと試し直します。

### 接続済みの機器を別のWi-Fiへ移す

接続済みのWi-Fiの機器は、初期化せずに、機器に渡すWi-Fi（接続先の設定の画面で選んだもの）へ移せます。
機器のコードを読んでその機器の面を開き、「「Wi-Fiの名前」へ移す」を押します。
このボタンは、機器が今つながっているWi-Fiが機器に渡すWi-Fiと違うときだけ出ます。
移すのには数分かかることがあります。
移した先のWi-Fiにつながらなかった機器は、自分で元のWi-Fiへ戻ります。
アプリは、元のWi-Fiに戻ったか、まだ応答が無いかを示し、機器の接続の状態を読み直します。
移した先のWi-Fiからmatterjs-serverへ届かない（家のネットワークから切り離したIoT用のWi-Fiなど）場合も、機器は元のWi-Fiへ戻ります。

## API

すべてJSONです。失敗時は `{"error": "コード", "message": "説明"}` を返します。

| メソッドとパス | 内容 | 主な失敗 |
| --- | --- | --- |
| `GET /api/devices` | 機器の一覧。接続の状態 `state`（`unconnected`・`connected`・`no_response`）と製品の情報を含み、コードは含みません。一度つながったのにmatterjs-serverに見えない機器は `left_fabric` が `true`（読めないときはnull）で、`left_at` に外れた時刻を持ちます。接続したことのある機器には、Matterのdevice typeから求めた種類 `kind`（`light`・`plug`・`aircon`・`sensor`・`other`）を付けます。照明以外で入り切りできる機器には、最後に読んだ入・切 `on`（`true`・`false`）を付けます。Mode Select（エアコンの子機の赤外線の方式など）を持つ機器には、選べるモードと今のモード `modes`（`{"current": 0, "options": [{"mode": 0, "label": "HITACHI_AC424"}, …]}`）を付けます。温湿度計（`sensor`）の `on` は、同じlabelのエアコンへ命令を送るか（既定は `true`）で、最後に測った値 `climate`（`{"temperature","humidity","battery"}`。℃・%・電池の%、測っていなければ `null`）も付けます | |
| `POST /api/devices` | QRコードか11桁のコードだけで機器を台帳に入れます。本文は `{"qr_payload": "MT:…"}` か `{"manual_code": "…"}`。新しい行は201、同じ機器の行があれば作らずに200で返します（`registered`） | 400 `missing_setup_code`・`invalid_qr_payload`・`invalid_manual_code` |
| `GET /api/devices/{id}` | 機器1台。一覧の項目に、登録したコードの全文 `qr_payload` または `manual_code` を加えます | 404 `device_not_found` |
| `PATCH /api/devices/{id}` | 機器の名前・labelの割り当て・無視の設定。本文は送った項目だけを変えます。`{"name": "押入れ1"}`、`{"label_ids": [1, 2]}`（割り当てを置き換え、`[]` で外す）、`{"ignored": true}`（`false` で戻す） | 400 `invalid_device_update`・`invalid_device_name`、404 `device_not_found`・`label_not_found` |
| `POST /api/devices/{id}/commission` | 台帳の機器を、記録したコードでmatterjs-serverへBluetoothで登録（commissioning）し、その行に識別子を補います。本文は要りません | 404 `device_not_found`、409 `no_setup_code`、422 `device_not_found`・`wrong_code`・`wifi_failed`・`thread_failed`・`commission_failed`、504 `commission_timeout`、502 `matter_server_unreachable`、503 `matter_server_not_configured`・`bluetooth_unavailable` |
| `POST /api/devices/{id}/wifi` | 接続済みのWi-Fiの機器を、初期化せずに機器に渡すWi-Fi（`for_devices`）へ移します。本文は要りません。既にそのWi-Fiにいれば何も送りません。成功すると `{"device": {…}}` を200で返します | 404 `device_not_found`、409 `wifi_not_set`・`not_on_wifi`、422 `wifi_reverted`、504 `wifi_reverting`、502 `matter_server_unreachable`、503 `matter_server_not_configured` |
| `POST /api/devices/{id}/on`・`/off` | プラグやエアコンなど、照明以外で入り切りできる機器1台を入・切にします。温湿度計は、同じlabelのエアコンへ命令を送るかを切り替え、入にしたらその場で判断して送ります。応答は `{"state": "on"}`・`"off"`・`"no_response"`（応答しない・時間内に答えない機器。理由 `reason` と、matterjs-serverの説明 `details` を付けます）。答えない機器へは、labelと同じく1秒後にもう一度送ります | 404 `device_not_found`、409 `not_connected`・`not_switchable`（照明と、入り切りの無い機器）、502 `switch_failed`・`matter_server_unreachable`、503 `matter_server_not_configured` |
| `POST /api/devices/{id}/mode` | Mode Selectを持つ機器1台を、そのモードの1つ `{"mode": 1}` に切り替えます。応答は `{"mode": 1}` | 404 `device_not_found`、409 `not_connected`・`no_modes`、422 `unknown_mode`、502 `mode_failed`・`matter_server_unreachable`、503 `matter_server_not_configured`、504 `no_response` |
| `DELETE /api/devices/{id}` | 機器の削除。その機器自身のmatterjs-serverの登録（node）も消します。機器を一覧に並べるブリッジは消しません。matterjs-serverに届かないときは台帳の行を残します | 404 `device_not_found`、502 `matter_server_unreachable`・`node_not_removed` |
| `GET /api/labels` | labelの一覧。性質（`auto`・`override_level`・`override_kelvin`）、設定ファイルに書かれた毎日の切り替え `schedule`、最後のON・OFF `on`（`true`・`false`・未操作の `null`）、割り当てた機器の台数 `device_count`、上書き中か `boosted` つき | |
| `POST /api/labels` | labelの作成。本文は `{"name": "work", "override_level": 254, "override_kelvin": 5000}`、`{"name": "ambient", "auto": true}` など（下の「label」） | 400 `invalid_label_name`・`invalid_label`、409 `duplicate_label_name` |
| `PATCH /api/labels/{id}` | labelの名前・性質のうち、送った項目だけを変更します。`override_level`・`override_kelvin` を `null` にすると上書きの値を外します | 400 `invalid_label_name`・`invalid_label`、404 `label_not_found`、409 `duplicate_label_name` |
| `DELETE /api/labels/{id}` | labelの削除。割り当てた機器は、ほかのlabelだけになります | 404 `label_not_found` |
| `POST /api/labels/{id}/on`・`/off`・`/toggle` | labelの機器（照明・プラグ・エアコン、無視の機器を除く）をON・OFF・切り替えにします（下の「label」）。`/toggle` は本文 `{"from": true\|false}`（押した時に見えていた状態）を受けます。応答は、行った操作 `action`（`on`・`off`・`release`）、操作後の `on`・`boosted`、件数（`switched`・`no_response`・`failed`・`missing`）、機器ごとの結果 `devices` と、登録が外れた機器 `missing_devices` です | 400 `invalid_toggle`、404 `label_not_found`、422 `label_has_no_devices`、503 `matter_server_not_configured`、502 `matter_server_unreachable` |
| `GET /api/wifi` | 保存したWi-Fiの一覧（`id`・`ssid`・機器に渡すものか `for_devices`）。パスワードは返しません | |
| `POST /api/wifi` | Wi-Fiの保存。本文は `{"ssid": "home-2g", "password": "…"}`。同じSSIDならパスワードを置き換えます。最初の1つ、または `"for_devices": true` で送ったものを機器に渡します | 400 `invalid_wifi` |
| `PUT /api/wifi/devices` | 機器に渡すWi-Fiの指定。本文は `{"id": 2}` | 404 `wifi_not_found` |
| `DELETE /api/wifi/{id}` | Wi-Fiの削除。機器に渡すものを消すと、残りの最初のものを渡します | 404 `wifi_not_found` |
| `POST /api/commission` | 0.1.32までのアプリの登録。Wi-FiかThreadかを指定して機器をmatterjs-serverへBluetoothで登録（commissioning）し、台帳に登録 | 400 `missing_setup_code`・`invalid_qr_payload`・`invalid_manual_code`・`invalid_network`・`invalid_device_name`、409 `wifi_not_set`、422 `device_not_found`・`wrong_code`・`wifi_failed`・`thread_failed`・`commission_failed`、504 `commission_timeout`、502 `matter_server_unreachable`、503 `matter_server_not_configured`・`bluetooth_unavailable`・`thread_not_ready` |
| `GET /api/meter` | SwitchBotの温度計の今の値。`{"address":"AA:BB:CC:DD:EE:01","name":"リビング","labels":[{"id":8,"name":"living"}],"on":true,"reading":{"temperature":26.7,"humidity":57,"co2":717,"battery":74},"received_at":1792143307,"fresh_for":300}`。`received_at` はUnix秒で、それから `fresh_for` 秒を過ぎると `reading` は `null` になります。未設定なら `address` も `null`、名前を付けていなければ `name` は `null` です。`labels` と `on` は、[エアコンの自動運転](#エアコンの自動運転)で温湿度計として動かすlabelと、動かすか（既定は `true`）です | |
| `PUT /api/meter` | SwitchBotの温度計の、本文にある項目だけを変えます。`name`（前後の空白を除いて1〜100文字。`null` で付けていない状態へ戻します）、`labels`（labelのidの配列）、`on`（`true`・`false`）。labelを変えるか入にすると、その場で判断してエアコンへ送ります。応答は `GET /api/meter` と同じです | 400 `invalid_meter`、404 `label_not_found` |
| `GET /api/aircon` | エアコンの自動運転。台帳のエアコンごとの今の状態 `aircons`（台帳の順。各要素は `{"id","name","state","on","mode","setpoint","rule","sensor","reading","reason"}`。`mode` は `cool`・`heat`・`dry`・`fan_only`・`auto`・`off`、`setpoint` は今の運転の設定温度℃、`rule` は適用中の自動運転ルール（無ければ `null`）。`sensor` は動かす温湿度計 `{"id","name"}`（SwitchBotの温度計は `id` が `null`、無ければ `null`）、`reading` はその室温・湿度 `{"temperature","humidity"}`、`reason` はそのエアコンの直近の判断の理由。matterjs-serverから読めないかエアコンが無ければ空の配列）、外気温 `outdoor`（`{"temperature","at","fetched_at","fresh"}`。`at` はその値の時刻、`fresh` は2時間以内か。まだ取っていなければ `null`）、家の位置 `location`（`{"name","latitude","longitude","registered"}`）、直近の実行 `runs`（新しい順に144回分） | |
| `GET /api/aircon/runs` | 14日分の実行の記録（古い順）。`?since=`（Unix秒）でそれ以降に絞れます。各回はエアコン1台分で、時刻 `at`、きっかけ `trigger`（`scheduled`・`sensor`。0.1.72までの記録には自動運転の入・切の `switch` もあります）、エアコンの名前 `aircon` とid `aircon_id`、温湿度計の名前 `sensor`、室温 `temperature`・湿度 `humidity`・外気温 `outdoor`、決めた命令 `command`、結果 `result`、理由 `reason` を持ちます | |
| `GET /api/location` | 家の位置。登録した住所 `address`、見つかった場所の名前 `name`、`latitude`・`longitude`、登録済みか `registered`。未登録なら東京（新宿）の座標です。`pin` は、電話が自宅で測った自宅そのものの位置 `{"latitude","longitude"}`（未登録なら `null`）で、[操作](#操作)の `near` が距離を測る起点です | |
| `PUT /api/location` | 本文 `{"address": "東京都新宿区西新宿2-8-1"}` の住所を国土地理院の住所検索で引き、最初の候補を家の位置にします。見つからないときと届かないときは前の位置のままです。本文が `{"pin": {"latitude": 35.6895, "longitude": 139.6917}}` なら自宅の位置 `pin` だけを置き、`{"pin": null}` で消します。住所を変えても `pin` は残ります。応答は `GET /api/location` と同じです | 400 `invalid_location`、404 `address_not_found`、502 `address_search_unreachable` |
| `GET /api/config` | 読み込み中のYAML設定ファイル（`configured`・`yaml`・`aircon`・`lights`・`schedules`・`scenes`） | |
| `POST /api/reload` | 起動時に指定したYAML設定ファイルを読み直します。読めない場合は前の設定のままです | 400 `invalid_config`、409 `config_not_configured` |
| `GET /api/scenes` | 設定ファイルの[操作](#操作)。読み込み中のYAML `yaml` と、操作一覧 `scenes`（`[{"name": "帰宅", "steps": ["near: 100", "door: unlock"]}, …]`） | |
| `POST /api/scenes/{name}/run` | 操作を実行します（下の「[操作](#操作)」）。本文は無くてもよく、電話からは `{"from": 0, "phone": "…", "location": {"latitude","longitude","accuracy","age_ms"}}` を送ります | 400 `invalid_run`、404 `scene_not_found` |
| `GET /api/phones` | 登録した電話の一覧（`id`・`name`・登録した時刻 `registered_at`） | |
| `PUT /api/phones/{id}` | 電話を登録します。本文は `{"name": "Pixel 9"}`。`id` は電話のアプリが自分で作る英数字とハイフンの8〜64文字で、同じ `id` なら名前だけを変えます | 400 `invalid_phone` |
| `DELETE /api/phones/{id}` | 電話の登録を消します | 404 `phone_not_found` |
| `GET /api/thread` | Threadの機器を登録できるか（matterjs-serverがThread網のdatasetを持つか）を `{"ready": true}` で返します | 503 `matter_server_not_configured`、502 `matter_server_unreachable` |
| `GET /api/status` | 台帳の機器ごとに、matterjs-serverで見えるか（`visible`）と今の `node_id`・`endpoint` | 503 `matter_server_not_configured`、502 `matter_server_unreachable` |
| `GET /api/lights` | 照明ごとの今の状態（`on`・`off`・`no_response`・`ignored`）と、無視の照明を除いた件数 | 503 `matter_server_not_configured`、502 `matter_server_unreachable` |
| `POST /api/lights/on` | 0.1.37までのアプリの照明オン。上書きの値を持たないlabelをすべてONにし、無視の照明と、上書きの値を持つlabelだけが付いた照明を除く全部の照明をオンにします。照明ごとの結果（`switched`・`no_response`・`failed`・`ignored`・`override`）と、それらを除いた件数を返します。プラグは切り替えません | 503 `matter_server_not_configured`、502 `matter_server_unreachable` |
| `POST /api/lights/off` | 0.1.37までのアプリの照明オフ。すべてのlabelをOFFにし（上書きもやめます）、全部の照明をオフにします。応答は `on` と同じ形です | 同上 |
| `POST /api/lights/boost` | 0.1.37までのウィジェットの「仕事」「作業」。本文 `{"label": "作業"}` の名前のlabelを `/toggle` と同じく切り替えます。応答は `/toggle` と同じ形で、`action` はONにしたとき `boost`、それ以外は `release` です | 400 `invalid_boost`、404 `label_not_found`、422 `label_has_no_lights`、503 `matter_server_not_configured`、502 `matter_server_unreachable` |
| `GET /api/lights/schedule` | 明るさと色温度の自動調整が有効か（`enabled`）、設定ファイルのキーフレーム（`keyframes`）、labelと割り当てた機器（`labels`）、直近の調整の記録（`runs`、新しい順に144回分） | |
| `POST /api/door/unlock` | 玄関のSESAMEの解錠をCANDY HOUSEのWeb APIへ送り、受け付けられたら `{"status":"accepted"}` を返します | 503 `sesame_not_configured`、502 `sesame_rejected`（CANDY HOUSEのHTTPステータスを `message` に含みます）・`sesame_unreachable` |
| `POST /api/door/lock` | 玄関のSESAMEの施錠をCANDY HOUSEのWeb APIへ送り、受け付けられたら `{"status":"accepted"}` を返します | 503 `sesame_not_configured`、502 `sesame_rejected`（CANDY HOUSEのHTTPステータスを `message` に含みます）・`sesame_unreachable` |
| `GET /api/pcs` | つながっているPCの一覧（名前の順）。`[{"name":"書斎","sleeping":false}]`。`sleeping` はPCが最後に知らせた状態で、知らせていなければ `null` です | |
| `GET /api/pcs/connect` | PCがつなぐWebSocket（下の「PC」） | |
| `POST /api/pcs/{name}/sleep`・`/wake` | PCへスリープ・復帰を送り、PCの結果を待ちます（最長10秒）。受け付けられたら `{"status":"accepted","sleeping":true}` を返します。名前はパスに入れるので、URLエンコードします | 404 `pc_not_connected`、502 `pc_rejected`（PCの理由を `message` に含みます）・`pc_disconnected`、504 `pc_no_answer` |
| `POST /mcp` | MCP（Streamable HTTP、JSONの応答だけ）。下の「MCP」 | |
| `GET /api/health` | 稼働確認と版（`{"status":"ok","version":"0.1.4"}`） | |
| `GET /healthz` | 稼働確認。1行目は `ok`、2行目からずっと動かす処理ごとの状態と起こし直した回数（上の「サーバーの起動」）。処理が終わってしまったら1行目が `stopped` | 503（処理が終わったとき） |

機器名は0〜100文字です。

### QRコードを読んだ時点で台帳に入れ、後から接続する

機器は、QRコード（または11桁のコード）を読んだ時点で `POST /api/devices` で台帳に入ります。名前は無くてよく、
後から `PATCH /api/devices/{id}` で付けます。QRコードからはVendor ID・Product ID（`vendor_id`・`product_id`）を読んで持ちます。
11桁のコードには入っていないので、その場合は `null` です。製品名（`product_name`）は、接続した機器がmatterjs-serverへ報告したものです。
同じ機器かどうかは、登録と同じくsetup passcodeとdiscriminatorの上位4ビットで判定します。
例えば3台の機器のQRコードを先に読んでおき、後から1台ずつ接続できます。

機器の一覧と1台の取得は、そのたびにmatterjs-serverの全nodeを読み、識別子から接続の状態 `state` を求めます。
`unconnected` は接続していない（またはmatterjs-serverにもう無い）、`connected` は接続済み、`no_response` はnodeがあるが応答しない機器です。
matterjs-serverの接続先が無い・接続できないときは `null` です。人が直す状態の欄はありません。
`wifi_ssid` は、Wi-Fiでつながっている機器が今いるWi-Fiの名前です（Network Commissioningの接続中のネットワーク）。それ以外の機器は `null` です。
`network` は、機器がつながるネットワーク（`wifi`・`thread`・`ethernet`、ブリッジ配下はブリッジのもの）で、分からなければ `null` です。
接続していない機器は識別子が無いので、照明の `missing_devices` には入りません。

`POST /api/devices/{id}/commission` は、行に記録したコードで `commission_with_code`（`network_only: false`）を送ります。
機器に渡すWi-Fi（`for_devices`）を保存していれば、先に `set_wifi_credentials` で渡します。保存が無ければWi-Fiは渡しません。
Wi-FiかThreadかは指定せず、機器の申告からmatterjs-serverが決めます（Thread網のdatasetはmatterjs-serverが持つものを使います）。
接続できたら、その行にVendorName・SerialNumber・Wi-FiのMACアドレスを補い、`{"node_id": …, "device": {…}}` を200で返します。
失敗の分類と打ち切りの時間は `POST /api/commission` と同じです。失敗した行はそのまま残り、`unconnected` のままです。
同じ識別子の機器が台帳の別の行にあれば（初期化して読み直した機器など）、その行を残し、読んだ行のコード、
その行に無い名前を移して、読んだ行を消します。labelと無視の設定は残した行のものです。

`POST /api/devices/{id}/wifi` は、Matterの仕様の手順でWi-Fiを差し替えます。
まず `device_command` で、機器のGeneral CommissioningにArmFailSafe（2分）を送ります。
続いてNetwork Commissioningで、今のネットワークをRemoveNetworkで外します。
AddOrUpdateWiFiNetworkで新しいWi-Fiを入れ、ConnectNetworkでつながせます。
ConnectNetworkの応答は、機器が元のネットワークを離れるため届かないことが多く、届かなくても先へ進みます。
新しいWi-Fiの上でCommissioningCompleteを受け付けられたら確定し、200を返します。
確定できないときは、ArmFailSafe（0秒）でfail-safeを終えます。ConnectNetworkが新しいWi-Fiを拒んだときと、fail-safeが切れるまで確定できなかったときです。
fail-safeが終わると、機器は元のネットワークに戻ります（Matterの仕様）。
その後に機器から接続中のネットワークを読みます。元のWi-Fiで応答すれば422 `wifi_reverted`、1分待っても応答が無ければ504 `wifi_reverting` です。
Wi-Fiのパスワードは機器への命令だけに入れ、応答とログには含めません。

`POST /api/commission` は、0.1.32までのアプリのために残しています。台帳の行を作らずに登録し、登録できたら行を作ります。
QRコードは `MT:` で始まるMatterのセットアップコードとして検証し、前後の空白は除いて保存します。
手動ペアリングコードは空白とハイフンを除いた11桁の数字にして、チェック数字とsetup passcodeを検証して保存します。
QRコードと手動ペアリングコードは、setup passcodeとdiscriminatorの上位4ビットが一致すれば同じ機器として扱います。

識別子は、matterjs-serverが機器から読んだBasic Information（ブリッジ配下の機器はBridged Device Basic Information）の
VendorNameとSerialNumberです。Aqara Hub M3配下のT2ではZigbeeのIEEEアドレス、TapoではWi-FiのMACがSerialNumberになります。
SerialNumberは大文字・小文字を区別せずに照らし合わせます（ブリッジが小文字で報告し、箱には大文字で書かれていることがあるため）。

`POST /api/commission` は、本文の `qr_payload` か `manual_code` のどちらか一方、`name`（任意）、
`network`（`wifi` か `thread`、既定は `wifi`）を受け取ります。`wifi` では、保存したWi-Fiのうち機器に渡すもの（`for_devices`）を
matterjs-serverへ `set_wifi_credentials` で渡してから、`commission_with_code`（`network_only: false`）でBluetooth経由の登録を行います。
機器に渡すWi-Fiが無ければ、登録を始めずに409 `wifi_not_set` を返します。本文のWi-Fiの項目は使いません。
`thread` ではWi-Fi情報を渡さず、matterjs-serverが持つThread網のdatasetで登録します。
matterjs-serverの `server_info` の `thread_credentials_set` がtrueでなければ、登録を始めずに `thread_not_ready` を返します。
Bluetoothの中継は、要求の前からmatterjs-serverの `/ble` に接続している電話などのBLE Proxyが務めます。
登録できたら、新しいnodeのBasic InformationのVendorNameとSerialNumber、Wi-Fi機器はGeneral DiagnosticsのWi-Fiインターフェースの
MACアドレスを読み、コードとともに台帳へ登録して201を返します。
同じ識別子かコードの機器が台帳にあれば新しく登録せず、その機器に欠けていた識別子を補って200で返します（`registered: false`）。
1回の登録は5分で打ち切ります。Wi-Fiのパスワードは応答とログには含めません。
`device_not_found` はペアリング待ちの機器がBluetoothで見つからない、`wrong_code` は見つかったがコードを受け付けない、
`wifi_failed` は機器がWi-Fiにつながらない、`thread_failed` は機器がThread網に参加できない、`commission_failed` はそれ以外（matterjs-serverの説明を `message` に含みます）です。
matterjs-server 1.5.0からは、失敗の理由 `reason`（`passcode-mismatch`・`not-discovered`・`timeout` など）で分けます。
`wrong_code` は `passcode-mismatch` のときだけで、Bluetoothが途中で切れた `Operation aborted` などは `commission_failed` です。

`GET /api/status` は、そのたびにmatterjs-serverの全nodeを読み、識別子から機器の今の `node_id` と `endpoint` を引きます。
node IDとendpointはmatterjs-serverが振る番号なので台帳には保存しません。
`visible: false` の機器は、matterjs-serverに見えないか識別子が無い機器で、matterjs-serverへの登録し直しが必要です。

照明APIは、要求のたびにmatterjs-serverの全nodeを読み、照明の種類（On/Off・Dimmable・Color Temperature・Extended Colorの各Light）を持ち、
On/Offの属性があるendpointを照明として扱います。Aqara Hub M3などのブリッジ配下の照明も、endpointごとに1台と数えます。
nodeが使えない照明と、ブリッジが届かないと報告している照明には命令を送らず、`no_response` とします。
命令は全部の照明へ一度に送るので、応答しない照明が他の照明を待たせません。
命令を受け付けた照明だけを `switched` に数え、エラーが返った照明は `failed`、2.5秒以内に応答の無かった照明は `no_response` です。
応答の無い照明へは、1秒後に全nodeを読み直し、届くようになった照明も含めて同じ要求の中でもう一度送ります。どちらの命令への応答も数えます。
2.5秒を過ぎても応答の無い照明は、全nodeをもう一度読み、On/Offが送った値へ変わっていれば `switched` に数えます（遅れて点いた照明）。
もとから送った値だった照明は、変わったと分からないので `no_response` のままです。
途中で接続が切れた場合は、2.5秒の間につなぎ直して、まだ応答の無い照明へ送り直します（オン・オフは状態に依らない指定なので、二重に届いても結果は同じです）。
期限までに受けた結果は、接続が戻らなくても返します。照明ごとの項目の `network` は、その機器がつながるネットワーク（`wifi`・`thread`・`ethernet`、ブリッジ配下はブリッジのもの）です。

`switched` 以外の照明には、理由 `reason` と、matterjs-serverの説明 `details`（エラーのときだけ）を付けます。

| `reason` | `result` | 意味 |
| --- | --- | --- |
| `not_connected` | `no_response` | nodeが使えないか、ブリッジが届かないと報告しているので送っていない |
| `no_answer` | `no_response` | 送ったが、時間内に答えが無い |
| `server_error` | `failed` | matterjs-serverが自分で断った（`Node 17 is not connected` など、機器へ届けられない） |
| `refused` | `failed` | 機器が断った（Matterの状態コード付き） |

送った命令に、受け付けかエラーの答えが1つも返らなかったとき、応答の `none_answered` は `true` です。
照明がそれぞれ応答しないのではなく、matterjs-serverが命令を処理していないことを示します。labelの入り切りの応答にもあります。

matterjs-serverとの通信は、接続（3秒）・全nodeの読み取り（5秒）・応答待ち・切断のどれにも期限があります。
接続は受けるが応答しないmatterjs-serverでも、要求と10分ごと・1分ごとの処理は止まりません。
照明・label・プラグの1回の要求がmatterjs-serverに使う時間は、全部で約15秒までです。
アプリが接続の後に応答を待つ20秒より短くしています。
照明の `name` は台帳の機器名で、台帳に無い照明は製品名です。台帳の機器のうち、一度つながったのにmatterjs-serverに見えないもの（登録が外れた機器）は `missing_devices` に並び、
`missing` に数えます。`missing_devices` の各機器は `id`・`name`・`state`（`left_fabric`）・`left_at`（見張りが知る外れた時刻、知らなければnull）を持ちます。状態の `GET /api/lights` は、matterjs-serverが最後に読んだOn/Offの値を返します。

#### 二度と応答しない照明を無視する

ブリッジ配下に残った電球など、二度と応答しない照明は、台帳の機器なら無視の対象にできます。
無視の照明には、全部オン・全部オフと自動調整の命令を送りません。全部オン・全部オフの件数（`switched`・`no_response`・`failed`・`missing`）と、
`GET /api/lights` の件数にも数えません。照明ごとの項目には、`result` または `state` が `ignored` として残ります。
応答の無い照明を自動で無視にはしません。

```sh
curl -X PATCH http://home-link.example:5011/api/devices/7 -H 'content-type: application/json' -d '{"ignored":true}'
# {"id":7,…,"ignored":true,…}
```

### label

labelは、照明とプラグ（On/Offを持つMatterの機器）をまとめて操作する単位です。1台に複数のlabelを付けられます（`PATCH /api/devices/{id}` の `label_ids`）。
SESAMEなどの錠はlabelの対象ではありません。

labelには、次の性質を持たせられます。

| 性質 | 内容 |
| --- | --- |
| `auto` | 自動調光連動。`true` のlabelの照明は、下の「明るさと色温度の自動調整」に従います |
| `override_level`・`override_kelvin` | 上書きの値（明るさ1〜254、色温度1000〜10000K）。2つは両方を指定するか、両方を `null` にします。ONの間、labelの照明をこの値に固定し、自動調整しません。`auto` とは同じlabelに持てません |

毎日の決まった時刻でのON・OFFは、設定ファイルの `schedules` にlabel名と時刻（Asia/Tokyo、`00:00`〜`23:59`）で書きます（下の「予定の実行」）。間に手で切り替えた状態は、次の時刻まで保ちます。

labelの操作（`POST /api/labels/{id}/on`・`/off`・`/toggle`）は、labelの機器のうち無視の機器を除く照明・プラグ・エアコンに送ります。

- **ON**: 機器をオンにします。上書きの値を持つlabelなら、その照明を上書きの値ですぐに点けます（`MoveToLevelWithOnOff` と `ExecuteIfOff` 付きの `MoveToColorTemperature`、`transitionTime` 0）。
  自動調整の対象になった照明があり、自動調整が有効なら、続けて自動調整を行います（`runs` の `trigger` は `label_on`）。
  上書きの値や自動調整を送れなかった照明は、その照明の結果（`failed`・`no_response` と `reason`）に出し、要求全体は失敗にしません。
- **OFF**: 機器をオフにします。オフにできた機器に付いた上書きのlabelも、上書きをやめます。
- **切り替え（toggle）**: labelの `on` が `true` でなければONにします。`true` なら、上書きの値を持たないlabelはOFFにし、
  上書きの値を持つlabelは上書きをやめます。上書きをやめた照明は、ほかのlabelで決まる状態に戻ります。
  本文に `{"from": true}` か `{"from": false}`（押した時にボタンが示していたlabelの状態）を送ると、labelの `on` の代わりにその状態から切り替えます。
  `from` が `true` なら切る側、`false` ならONです。表示が古いボタンでも、押した結果が表示のとおりになります。
  本文が無いか `{}` なら、labelの `on` で決めます。ほかの本文は400 `invalid_toggle` です。
  ほかの上書き中のlabelがあればその値のまま、ONの（OFFでない）自動調光連動のlabelがあればその時刻の目標値へすぐ戻り（`ExecuteIfOff` なし、`transitionTime` 0）、
  どちらでもなければ消えます。プラグも同じく、自動調光連動のlabelに入っていなければ切ります。
  ほかの上書き中のlabelが持つ照明へは何も送らず、結果は `override` です（`switched` に数えません）。

labelの `on` は、切り替えが届いた後、上書きの値を送る前に保存します。照明の全部オン・オフ（`POST /api/lights/on`・`/off`）も同じです。

- labelの機器のどれか1台でも切り替えを受け付けたlabelだけが、新しい `on` になります。1台も受け付けなかったlabelは、照明の実際と合わせて元の `on` のままです。
- 全部オフでは、照明を1台も消せなかったlabel（プラグだけのlabelを含みます）は元の `on` のままです。
- matterjs-serverに届かず502を返したときは、どのlabelの `on` も変えません。

#### 予定の実行

毎分0秒に、その分の予定を実行します。1分の実行は次の分を待たせず、labelごとに別々に進みます。同じlabelの予定は、時刻の順に1つずつ実行します。

- 前の実行が長引いたり、更新でhome-linkが作り直されたりして、ある分の実行が遅れたり抜けたりしても、次の実行がそれまでの分（10分前まで）の予定もまとめて実行します。
  起動したときも、すぐにそれまでの分を実行します。最後に実行した分はデータベースに保存するので、再起動をまたいでも抜けません。
  10分より長く止まっていた間の予定は実行しません。古い予定を後から送って、今の部屋の状態を変えないためです。
  初めて起動したとき（保存した分が無いとき）は、次の分から実行します。
- 抜けた分に同じlabelの予定がいくつもあるときは、最後の予定だけを送ります（点けてすぐ消すことはしません）。
- 実行した分は、その分の予定を各labelへ1回送った時点で保存します。送り直しを待つ間に再起動しても、同じ予定をもう一度送りません。
  最初の送信の途中で止まったときは、起動後にもう一度送ります（オン・オフは状態に依らない指定なので、二重に届いても結果は同じです）。
- 応答しなかった機器（`no_response`）とmatterjs-serverが届けられなかった機器（`server_error`）へは、30秒あけて2回まで送り直します。
  matterjs-serverに届かなかったときは、labelの全部の機器へ送り直します。間にlabelが手で切り替えられたら、送り直しをやめます。
- 予定ごとにログへ `label switched on schedule`（`attempt` は送り直しの回数）を残し、送り直しても応答しない機器が残ったら `warn` を残します。

1台の照明に性質の違うlabelが付いているときは、次の順に決めます。labelの順はidの小さい順です。

1. 無視の照明には何も送りません。
2. 上書き中（上書きの値を持ち、`on` が `true`）のlabelがあれば、最初のlabelの値に固定し、自動調整しません。
3. 自動調光連動のlabelがあり、そのどれかの `on` が `false` でなければ（未操作の `null` を含みます）、自動調整に従います。
4. 自動調光連動のlabelがすべてOFFなら、自動調整は何も送りません（`decision` は `all_off`）。
5. 自動調光連動のlabelが無い照明は、自動調整しません（`decision` は `manual`）。台帳に無い照明も同じです。

例えば次のように使います（`254` が100%、`203` が80%です）。

| label | 性質 | 使い方 |
| --- | --- | --- |
| `ambient` | `auto: true` | 普段の照明。ON/OFFで点け消しし、点いている間は自動調整に従います |
| `work` | 上書き 254・5000K | 仕事用のデスクライト。切り替えで100%・5000Kで点け、もう一度押すと消えます |
| `game`・`kitchen` | 上書き 203・5000K | `ambient` の照明の一部。切り替えで昼の明るさにし、もう一度押すと `ambient` の自動調整に戻ります |
| `razor` | 設定ファイルの `schedules` で 00:00 ON・05:00 OFF | 電気シェーバーをつないだプラグ。夜中だけ電源を入れます |

```sh
curl -X POST http://home-link.example:5011/api/labels -H 'content-type: application/json' -d '{"name":"ambient","auto":true}'
# 201 {"id":1,"name":"ambient","auto":true,"override_level":null,"override_kelvin":null,"on":null,"schedule":[],"device_count":0,"boosted":false}

curl -X PATCH http://home-link.example:5011/api/devices/5 -H 'content-type: application/json' -d '{"label_ids":[1,2]}'
# {"id":5,…,"labels":[{"id":1,"name":"ambient"},{"id":2,"name":"game"}],…}

curl -X POST http://home-link.example:5011/api/labels/2/toggle
# {"label":"game","action":"on","on":true,"boosted":true,"switched":3,"no_response":0,"failed":0,"missing":0,
#  "devices":[{"node_id":1,"endpoint":3,"name":"リビング1","result":"switched"},…],"missing_devices":[]}
```

### エアコンの自動運転

台帳の無視していないエアコンは、それぞれ同じlabelを付けた温湿度計の室温で動きます。
例えば寝室のエアコンと温湿度計に `bedroom`、リビングのエアコンとSwitchBotの温度計に `living` のlabelを付けると、寝室は寝室の温湿度計、リビングはSwitchBotの温度計の室温で動きます。
温湿度計は、台帳の温湿度計（`sensor`）と、SwitchBotの温度計（labelと入・切は温度計の画面か `PUT /api/meter` で付けます）です。
同じlabelに温湿度計が複数あるときは、自動運転が入で、応答して室温を測れている最初の1台（台帳の順、SwitchBotの温度計は最後）を使います。
SwitchBotの温度計は、最後の受信から5分を過ぎると使いません。

10分ごと（毎時0分・10分・…）と、温湿度計を入にしたときに、エアコンごとに設定ファイル（`aircon`）のルールへ照らして運転を決めます。
設定が無いエアコン（`aircon` が空、該当labelも `default` も未定義、または対象labelが空の `{}`）は何も送りません。
label名のエントリがあれば `default` より優先されます。

設定できる項目は次のとおりです。使う条件だけを書けます。

| 項目 | 意味 |
| --- | --- |
| `cool_above`・`cool_to` | 室温が `cool_above`（℃）を超えたら、冷房を `cool_to`（16〜32℃）にする（2つ組で指定） |
| `stop_below` | 室温が `stop_below`（℃）を下回ったら、暖房以外の運転を止める |
| `heat_below`・`heat_to` | 室温が `heat_below`（℃）を下回ったら、暖房を `heat_to`（16〜32℃）にする（2つ組で指定） |
| `heat_until` | 暖房中に室温が `heat_until`（℃）以上になったら止める |

- エアコンは信号のたびに鳴るので、エアコンの子機の今の状態（Matterの属性）と比べ、変わるときだけ送ります。
  リモコンで変えた状態は子機に伝わらないため、比べる対象は最後にhome-linkなどが子機へ送った状態です。
- 風量は自動です。設定温度はエアコンの範囲（16〜32℃）に収まるよう、使わない側の設定温度を2℃離して送ります。
- 温湿度計が無い・切・応答しない・室温を測れていないときは、エアコンを変えません。
- エアコンの入り切りは、labelの操作と `POST /api/devices/{id}/on`・`/off` で行います（[エアコンをまとめて入り切りする](#エアコンをまとめて入り切りする)）。照明の全部オン・全部オフと照明の調整では切り替わりません。
- 子機の赤外線の方式は、機器の画面の「モード」で選びます。方式ごとの「入」「切」は、その方式に切り替えてから入・切を送ります。子機は入・切が変わったときだけ送るので、既に同じ状態なら逆を送ってから送り直します。
- 各回には、登録した住所の外気温（Open-Meteo、未登録なら東京・新宿）も記録します。判断には使いません。
  住所はhome-linkのデータベースにだけ保存し、ログには出しません。

```sh
curl -s localhost:5011/api/aircon
# {"aircons":[{"id":23,"name":"エアコン","state":"connected","on":true,"mode":"cool","setpoint":25.0,
#              "rule":{"cool_above":25.0,"cool_to":25,"stop_below":22.0,"heat_below":15.0,"heat_to":20,"heat_until":22.0},
#              "sensor":{"id":27,"name":"寝室・温湿度計"},"reading":{"temperature":26.4,"humidity":48.2},
#              "reason":"室温が26.4℃で25℃を超えているが、冷房25℃で運転中"},
#             {"id":28,"name":"リビングのエアコン","state":"connected","on":false,"mode":"cool","setpoint":26.0,
#              "rule":{"cool_above":25.0,"cool_to":25,"stop_below":22.0,"heat_below":15.0,"heat_to":20,"heat_until":22.0},
#              "sensor":{"id":null,"name":"リビング"},"reading":{"temperature":24.1,"humidity":61.0},
#              "reason":"室温が24.1℃で22〜25℃のため、変えない"}],
#  "outdoor":{"temperature":15.0,"at":"2026-11-06T20:00:00+09:00","fetched_at":"2026-11-06T20:00:12+09:00","fresh":true},
#  "location":{"name":"東京都新宿区西新宿二丁目８番","latitude":35.689629,"longitude":139.691772,"registered":true},
#  "runs":[{"at":"2026-11-06T20:00:12+09:00","trigger":"scheduled","aircon":"リビングのエアコン","aircon_id":28,"sensor":"リビング",
#           "temperature":24.1,"humidity":61.0,"outdoor":15.0,"command":null,"reason":"室温が24.1℃で22〜25℃のため、変えない","result":"unchanged"},…]}
```

`runs` の `result` は次のどれかです。

| `result` | 意味 |
| --- | --- |
| `sent` | エアコンが受け付けた |
| `unchanged` | 送る必要が無かった |
| `disabled` | 設定ファイルにそのエアコン向けの自動運転ルールが無い |
| `held` | labelか機器の入り切りで切ってあるため送らなかった（入れると再開します。0.1.72までの記録では、自動運転の切） |
| `no_reading` | 同じlabelに入の温湿度計が無いか、室温を測れていない |
| `no_aircon` | エアコンが見つからない |
| `no_response`・`refused`・`failed` | 届かなかった・断られた・matterjs-serverに届かない。次の回にもう一度判断します |

### 明るさと色温度の自動調整

設定ファイルの `lights` にキーフレームを書くと、10分ごと（毎時0分・10分・…）に、自動調光連動のlabelの照明のうち点いているものの明るさと色温度を、その時刻の値へ合わせます。`lights` を書かないときは無効です。
明るさの割合はLevel Controlの254を100%とします（80%は203、40%は102）。YAMLでは `level`（1〜254）か `percent`（1〜100）のどちらかを選べます。

- 各キーフレームの時刻 `at` には `"HH:MM"`（Asia/Tokyo）、`sunrise`、`sunset` を書けます。`sunrise`・`sunset` には下限 `earliest` と上限 `latest` を付けられます。
- 隣り合うキーフレームの間は明るさ・色温度とも線形に補間します。`hold: true` を付けたキーフレームは次のキーフレームまでその値で一定に保ちます。
- 日の出・日の入りは、家の位置（`PUT /api/location`、未登録なら東京・新宿）とAsia/Tokyoの時刻で計算します。
- 値は全体の設定だけを使います。labelごとの値はありません。
- 色温度と明るさは、照明ごとに報告された範囲へ収めます。色温度に対応しない照明へは色温度を、調光しない照明へは明るさを送りません。
- 定時の1回の変化は30秒（`transitionTime` 300）かけて移します。
- 前回送った値と同じ値は送りません。送った値はメモリだけに持ち、再起動後は改めて送ります。
- ただし、照明が今報告している明るさ（`8/0`）か色温度（`768/7`）が前回送った値から離れていれば（明るさ2・色温度5mired超）、送り直します。
  壁のスイッチで電源を入れ直して明るく・青白く戻った照明を、次の調整で直すためです。自動調光連動のlabelが無い照明（`manual`）には送りません。
- labelのONや照明オンの後の調整は、そのとき点けた照明だけを対象にします。ほかの照明は次の10分ごとの調整に任せ、応答しない照明で要求を待たせません。

点灯を伴う書き込みはしません。

- 調整のたびに、送る直前に各照明のOn/Offを照明から読み直し、点いている照明にだけ送ります。
- 消えている照明、届かない照明には何も送りません。
- 命令はLevel Controlの `MoveToLevel` とColor Controlの `MoveToColorTemperature` で、`ExecuteIfOff` を立てません。
  読んだ後に消された照明は、命令を無視して消えたままです。
- 自動調光連動のlabelをOFFにすると、次にONにするまで、ほかの手段で点けられた照明も含めて、そのlabelの照明へ何も送りません。
  labelのON・OFFはDBに保存し、再起動しても保ちます。照明ごとのオン・オフは保存せず、毎回matterjs-serverから読みます。
- labelのONや照明オンで点けた照明は、点灯の報告が遅れるブリッジ配下の照明もあるため読み直さず、前回と同じ値でも、
  `MoveToLevelWithOnOff` と `ExecuteIfOff` 付きの `MoveToColorTemperature` ですぐに（`transitionTime` 0）送ります。

`runs` は調整ごとに、時刻（`at`）、きっかけ（`trigger`: `scheduled`・`label_on`・`lights_on`）、全体の設定の目標値（`level`・`kelvin`）、
日の出・日の入り、送った命令の数（`commands`）、照明ごとの判断（`decision`）を持ちます。
照明ごとに、割り当てたlabelの名前（`labels`、無ければ `[]`）と、その照明の目標値（`target_level`・`target_kelvin`、上書き中は上書きの値）も持ちます。
判断は、送った `sent`、自動調光連動のlabelがすべてOFFの `all_off`、自動調光連動のlabelが無い `manual`、上書き中の `override`、無効の `disabled`、消えていた `off`、届かない `no_response`、
エラーが返った `failed`、調光にも色温度にも対応しない `unsupported`、前回と同じ値の `unchanged`、無視の照明の `ignored` です。
`sent` の照明の `level`・`mireds` は、前回から変わって送った値だけを持ちます。
記録はメモリだけに持ち、再起動で消えます。

```sh
curl http://home-link.example:5011/api/lights/schedule
# {"enabled":true,"keyframes":[…],"labels":[{"id":1,"name":"ambient","auto":true,…,"devices":[{"id":5,"name":"リビング1"},…]},…],
#  "runs":[{"at":"2026-10-05T23:00:00+09:00","trigger":"scheduled","sunrise":"05:39","sunset":"17:23","level":102,"kelvin":3000,"commands":2,
#   "lights":[{"node_id":1,"endpoint":3,"name":"リビング1","labels":["ambient"],"target_level":102,"target_kelvin":3000,
#              "decision":"sent","level":102,"mireds":333},
#             {"node_id":5,"endpoint":1,"name":"デスク","labels":["work"],"target_level":102,"target_kelvin":3000,"decision":"manual"},…]},…]}
```

### 0.1.36からの移行

0.1.36までの「照明オン」「照明オフ」、labelの「明るくする」（boost）、専用のlabel（`dedicated`）、labelごとの値（`day_level`・`night_level`・`cool_kelvin`・`warm_kelvin`）は、labelの性質に置き換わりました。
更新後の最初の起動で、照明の動きが変わらないように次のとおり移ります。labelの名前・idと機器への割り当ては残ります。

- それぞれのlabelは、上書きの値を持つlabelになります。値はそのlabelの `day_level`・`cool_kelvin`（無ければ全体の昼の値）です。
  明るくしている最中だったlabelはONのまま（上書き中）です。専用のlabel（仕事用のデスクライトなど）も、その値（例えば254・5000K）の上書きになります。
- 専用のlabelが付いていない台帳の機器は、すべて新しい自動調光連動のlabel「自動調光」に入ります。これまで自動調整されていた照明が、続けて自動調整されます。
  「自動調光」は、最後に押されたのが「照明オフ」ならOFF、「照明オン」ならONで始まります。
  プラグもこのlabelに入るため、「自動調光」のON・OFFはプラグも切り替えます。labelを付け替えたら、このlabelは消してかまいません。
- labelごとの値は使われなくなり、全体の設定だけで調整します。台帳に無い照明は自動調整されなくなります。
- `GET /api/lights/schedule` の `intent` はなくなりました。0.1.37までのアプリが読む `labels` の `name`・`boosted` は残ります。
- `POST /api/labels`・`PATCH /api/labels/{id}` に `day_level` などの値や `dedicated` を送ると400 `invalid_label` です。

### 操作

操作は、名前と、上から順に実行するステップの並びです。設定ファイルの `scenes` に書きます。
書き換えた後は `SIGHUP` または `POST /api/reload` で即座に反映できます。設定ファイルに `scenes` を書かないときは空です。

| ステップ | 内容 |
| --- | --- |
| `on: <label>`・`off: <label>` | その名前のlabelを入・切にします（`POST /api/labels/{id}/on`・`/off` と同じ） |
| `door: lock`・`door: unlock` | 玄関を施錠・解錠します |
| `sleep: <PC>`・`wake: <PC>` | その名前のPCをスリープ・復帰させます |
| `http: POST http://…` | HTTPの要求を送ります（GET・POST・PUT・PATCH・DELETE）。`body:` にYAMLで書いた値をJSONで付けられます。2xx以外は失敗です |
| `near: 100` | 登録した電話が自宅（`pin`）から100m以内に入るまで、ここで待ちます。`wait: 30` は電話が待つ分（1〜180、既定30）で、過ぎたら続きは実行しません |

たとえば、エアコンは押した時に入れ、解錠と照明は自宅に着いてからにするなら、設定ファイルの `scenes` にこう書きます。

```yaml
scenes:
  帰宅:
    - on: 空調
    - near: 100
      wait: 30
    - door: unlock
    - on: room
```

`POST /api/scenes/{name}/run` は、`from` 番目（0から）のステップから順に実行し、各ステップの結果を返します。
`from` に指定できるのは、0か、止まった `near` のステップの番号だけです。

```json
{"scene": "帰宅", "status": "done", "failed": 1,
 "steps": [{"step": "near: 100", "result": "ok", "distance": 42.0},
           {"step": "door: unlock", "result": "ok"},
           {"step": "on: room", "result": "failed", "error": "label_not_found", "message": "labelの「room」がありません"}]}
```

- 失敗したステップがあっても、次のステップへ進みます。`failed` は失敗した数です。
- `near` を通せないときは、そこで止まって `{"status": "waiting", "next": 1, "wait": 30, "reason": "far", "distance": 812.0, …}` を返します。電話は位置を読むたびに `from` に `next` を入れて送り直し、`done` が返るか `wait` 分が過ぎるまで続けます。
- `near` を通すのは、登録した電話（`phone`）が送った位置 `location` で、測ってから60秒以内（`age_ms`）、精度（`accuracy`、m）が指定の距離以内、自宅の `pin` からの距離が指定以内のものだけです。
- `reason` は `no_phone`（電話からの要求でない。管理画面やMCPからの実行）、`phone_not_registered`、`home_not_set`（`pin` が無い）、`no_location`、`stale`、`vague`、`far` のどれかです。
- 位置はログに出しません。出すのは操作の名前・結果・自宅からの距離です。

### PC

PCは `ws://home-link.example:5011/api/pcs/connect` へ自分からつなぎ、つないだままにします。PCに受信のポートを開ける必要はありません。
home-linkは今つながっているPCだけをメモリに持ち、台帳には保存しません。
メッセージはJSONのテキストで、`type` で分かれます。

| 向き | `type` | 内容 |
| --- | --- | --- |
| PC → home-link | `hello` | つないで最初の10秒以内に1回。`{"type":"hello","name":"書斎","sleeping":false}`。`name` は1〜100文字で、PCごとに分けます。`sleeping` は省略できます |
| PC → home-link | `state` | 状態が変わったとき。`{"type":"state","sleeping":true}` |
| home-link → PC | `command` | `{"type":"command","id":7,"action":"sleep"}`。`action` は `sleep`・`wake` |
| PC → home-link | `result` | 命令ごとに1回。`{"type":"result","id":7,"ok":true,"sleeping":true}`。断るときは `"ok":false` と理由の `message` |
| home-link → PC | `error` | helloが正しくないとき、理由を送って接続を閉じます |

- 同じ名前で新しくつなぐと、home-linkは前の接続を閉じて新しい方を使います。
- home-linkは20秒ごとにpingを送ります。pongを含めて60秒何も届かなければ、切れたものとして一覧から外します。
- 何をスリープと呼ぶか（画面を暗くするだけか、OSのスリープか）はPCが決めます。

[websocat](https://github.com/vi/websocat)でPCの代わりにつなぎ、命令が届くことを試せます。

```sh
websocat ws://home-link.example:5011/api/pcs/connect
{"type":"hello","name":"pc1","sleeping":false}
```

別の端末から送ると、websocatの画面に命令が出ます。10秒以内に `result` を返さなければ、APIは504 `pc_no_answer` を返します。

```sh
curl -X POST http://home-link.example:5011/api/pcs/pc1/sleep
# websocatの画面: {"action":"sleep","id":1,"type":"command"}
# websocatへ入力: {"type":"result","id":1,"ok":true,"sleeping":true}
# 200 {"sleeping":true,"status":"accepted"}
```

### MCP

`POST /mcp` は、[MCP](https://modelcontextprotocol.io/)のStreamable HTTPのサーバーです。JSON-RPCの1件に、JSONで1件を返します（SSEは使いません）。
APIと同じポートで、認証はありません。道具はAPIへの要求に置き換えて実行し、APIの応答の本文を `content` の文字で返します。APIが失敗を返すと `isError` が `true` です。

| 道具 | 引数 | 対応するAPI |
| --- | --- | --- |
| `list_labels` | なし | `GET /api/labels` |
| `create_label` | `name`、`auto`・`override_level`・`override_kelvin`（任意） | `POST /api/labels` |
| `update_label` | `id` と、変える項目 | `PATCH /api/labels/{id}` |
| `delete_label` | `id` | `DELETE /api/labels/{id}` |
| `list_devices` | なし | `GET /api/devices` |
| `set_device_labels` | 機器の `id`、`label_ids` | `PATCH /api/devices/{id}` |
| `label_on`・`label_off`・`label_toggle` | `id` | `POST /api/labels/{id}/on`・`/off`・`/toggle` |
| `list_pcs` | なし | `GET /api/pcs` |
| `sleep_pc`・`wake_pc` | PCの `name` | `POST /api/pcs/{name}/sleep`・`/wake` |
| `get_scenes` | なし | `GET /api/scenes` |
| `run_scene` | 操作の `name` | `POST /api/scenes/{name}/run`（`near` のステップで止まります） |

```sh
claude mcp add --transport http home-link http://home-link.example:5011/mcp
```

### 例

```sh
curl -X POST http://home-link.example:5011/api/devices -H 'content-type: application/json' \
  -d '{"qr_payload":"MT:Y.K9042C00KA0648G00"}'
# 201 {"registered":true,"device":{"id":9,"name":"","vendor":null,"serial_number":null,"mac":null,
#      "vendor_id":65521,"product_id":32768,"state":"unconnected","product_name":null,"labels":[],"ignored":false,"created_at":"2026-10-21T03:30:00Z"}}

curl -X POST http://home-link.example:5011/api/devices/9/commission
# 200 {"node_id":17,"device":{"id":9,…,"vendor":"Tapo","serial_number":"AABBCCDDEEFF","mac":"AABBCCDDEEFF","state":"connected","product_name":"Smart Bulb",…}}
# 422 {"error":"wifi_failed","message":"機器がWi-Fi「home-2g」に接続できませんでした"}

curl -X PATCH http://home-link.example:5011/api/devices/9 -H 'content-type: application/json' -d '{"name":"押入れ1"}'

curl http://home-link.example:5011/api/status
# {"devices":[{"endpoint":null,"id":1,"name":"天井灯","node_id":null,"visible":false},{"endpoint":0,"id":2,"name":"読書灯","node_id":5,"visible":true}],"version":"0.1.4"}

curl -X POST http://home-link.example:5011/api/lights/off
# {"action":"off","switched":10,"no_response":1,"failed":0,"missing":1,
#  "lights":[{"node_id":1,"endpoint":2,"name":"Aqara LED Bulb T2","result":"no_response"},
#            {"node_id":5,"endpoint":1,"name":"読書灯","result":"switched"},…],
#  "missing_devices":[{"id":1,"name":"天井灯","state":"left_fabric","left_at":1792940460}]}

curl http://home-link.example:5011/api/lights
# {"on":0,"off":10,"no_response":1,"missing":1,"lights":[{"node_id":5,"endpoint":1,"name":"読書灯","state":"off"},…],"missing_devices":[…]}
```

## 開発

ビルド、テスト、リリースの手順は[開発ガイド](docs/development.md)、
Androidアプリの画面の規則は[DESIGN.md](DESIGN.md)にあります。

## ライセンス

[MIT License](LICENSE)
