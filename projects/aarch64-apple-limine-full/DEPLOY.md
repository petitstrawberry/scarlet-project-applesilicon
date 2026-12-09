# Apple Silicon デプロイ手順

## 前提

- m1n1 がターゲット Mac にインストール済み（`kmutil configure-boot`）
- `csrutil disable` + `nvram boot-args=-v` でバックドア proxy mode 有効
- USB-C ケーブルでホスト接続
- nix develop 環境（pyserial, construct 含む）
- nested submoduleを含むsource取得済み（`git submodule update --init --recursive`）

## 1. U-Boot ビルド（Docker）

blkmap bootcmd 入りの U-Boot をビルド：

```bash
cd projects/aarch64-apple-limine-full
./build-uboot.sh j293
```

これは最初に固定済み m1n1 source から `build/m1n1.bin` を再生成し、
Docker 内で `make apple_m1_defconfig && make` を実行する。
新しい m1n1、DTB、U-Bootを含む
`.scarlet/firmware/boot-j293.bin`と入力manifestを再生成する。

## 2. Scarlet イメージビルド

イメージは Nix でビルドする（`nix/packages.nix`、構成は `images.nix`）。

```bash
nix build --accept-flake-config .#scarlet-boot-apple
```

出力：`result/.scarlet/images/limine-aarch64-apple-full.img`。現在のbase＋CLI＋SGFX構成は80MiB。
このイメージはrootfsを含まず、initramfsから起動する。`.#scarlet-boot-apple` は
リリースカーネル、`.#scarlet-boot-apple-debug` は BSP の dev プロファイルの
カーネルを載せる。開発用バイナリはRAM起動枠の1GiBを超える場合があるため、
実機起動にはリリース版を使う。rootfs は `.#scarlet-rootfs-apple`、USB 用 GPT
ディスクは `.#scarlet-usb-rootfs-apple`。

## 3. デプロイ（m1n1 HV モード）

ターゲット Mac を再起動 → m1n1 のバックドア proxy mode（5秒間）に入る。

デバイス名を確認：
```bash
ls /dev/cu.usbmodem*
# /dev/cu.usbmodemC02DN1XV0KPF1 = proxy
# /dev/cu.usbmodemC02DN1XV0KPF3 = vUART (UART capture)
```

デプロイ実行：
```bash
python3 projects/aarch64-apple-limine-full/tools/deploy_m1n1_usb.py \
  --release \
  --proxy-device /dev/cu.usbmodemC02DN1XV0KPF1 \
  --secondary-device /dev/cu.usbmodemC02DN1XV0KPF3 \
  --connect-timeout 60
```

スクリプトは起動前に `nix build` でブートイメージをビルドする（`--release` で
`scarlet-boot-apple`、指定しなければ `scarlet-boot-apple-debug`）。結果は
`.scarlet/nix/boot` にリンクされ、`--no-build` はビルドせずにそのイメージを使う。
別のイメージは `--image` で渡す。project runner（`tools/run.sh`）も同じく
ビルドしてから起動する。
`--no-build`はScarlet imageだけを対象とし、m1n1/U-Boot payloadは
chainload前に検査される。デフォルトの`--payload-build auto`は入力変更時だけ
payloadを再生成する。`always`は強制再生成、`never`はstale時に停止する。

M1/t8103ではHV・bare両モードとも、DCPext/AVDパッチより先に
`apple_agx_dtb.py`を必ず適用する。`/reserved-memory`へ`hw-cal-a`・`hw-cal-b`・
`globals`の空の`no-map`付き無効ノードを用意し、GPUの`memory-region`と
`memory-region-names`へ3領域を追加する。既存の`ttbs`・`pagetables`・`handoff`と
合わせて6領域が名前・phandleで対応する。内側m1n1が実際の校正データを生成し、
物理アドレス・サイズ・`debug,*-size`を設定してからU-Bootへ渡す。
パッチは元のm1n1本体と圧縮U-Bootを保持してDTBだけを変更し、再適用しても変化しない。
非ゼロの予約アドレスが既に設定されたDTBは拒否するため、起動後DTBを流用せず、
ビルドで生成した起動前payloadを使用する。

デフォルトでは `deploy_m1n1_usb.py` が m1n1 の live ADT から
`/arm-io/avd` と `/arm-io/dart-avd` を読み、guest payload 内 DTB に
Apple AVD/DART node をメモリ上で注入する。あわせて m1n1 proxy 経由で
`/arm-io/dart-avd` と `/arm-io/avd` の PMGR power を enable する
（古いローカル m1n1 では PMGR clocks enable にフォールバックする）。

J293では同じpayload読込時に、固定のType-C DCPext構成もguest DTBへ注入する。
これはlive ADTには依存せず、左手前Type-Cポート、DCPext alias、mailbox/DART、
ATC1 PHY/crossbarをstage 2 m1n1がDTBを処理する前に有効化する。無効化する場合は
`--dcpext-dtb-patch off`、パッチ失敗時に停止する場合は
`--dcpext-dtb-patch require`を指定する。

AVD DTB patch を必須にして失敗時に止める場合：

```bash
python3 projects/aarch64-apple-limine-full/tools/deploy_m1n1_usb.py \
  --no-build \
  --avd-dtb-patch require \
  --avd-pmgr require \
  --proxy-device /dev/cu.usbmodemC02DN1XV0KPF1 \
  --secondary-device /dev/cu.usbmodemC02DN1XV0KPF3
```

AVD patch を無効にする場合は `--avd-dtb-patch off --avd-pmgr off` を付ける。
offline で `boot-*.bin` を直接パッチする場合は、ADT から保存した情報と同じ
形式の JSON を `SCARLET_AVD_INFO_JSON=/path/to/avd.json ./build-uboot.sh j293`
で渡す。

## フロー

```
deploy_m1n1_usb.py
  ├─ chainload.py -r m1n1.bin     (subprocess, 公式ツール)
  ├─ UartInterface() 新規接続      (run_guest.py と同じ)
  ├─ ProxyUtils(heap_size=128MB)
  ├─ hv.init()                    (HV 初期化, vUART マップ)
  ├─ AGX DTB patch                (M1校正3ノード＋GPU予約6領域参照)
  ├─ DCPext DTB patch             (J293固定Type-C構成 → guest payload DTB)
  ├─ AVD DTB patch                (live ADT → guest payload DTB)
  ├─ PMGR power enable            (/arm-io/dart-avd, /arm-io/avd)
  ├─ hv.load_raw(boot-j293.bin)   (m1n1+DTB+U-Boot を HV ゲストとしてロード)
  ├─ writemem(0x900000000, image) (Limine FAT イメージを RAM に push)
  └─ hv.start()                   (ゲスト起動)
      → 内側 m1n1 (EL1) が U-Boot を起動
        → CONFIG_BOOTCOMMAND:
          blkmap create s; blkmap map s 0 0x200000 mem 0x900000000
          load blkmap 0:1 ... /EFI/BOOT/BOOTAA64.EFI
          bootefi
        → Limine → Scarlet kernel
```

## UART 操作

対話端末から実行した場合、`deploy_m1n1_usb.py` は tmux を起動し、HV/m1n1 操作用ペインと secondary UART の UART console ペインを左右に分ける。UART console ペインは picocom を `--omap crlf --imap lfcrlf -b 500000` 相当で起動する。

UART デバイスは chainload/reboot の途中で一度消えることがあるため、右ペインでは `deploy_m1n1_usb.py --uart-console-only` が親プロセスとして残り、picocom が終了しても再接続し続ける。止める場合は UART ペインで Ctrl-C を押す。

secondary UART が既に別プロセスで開かれている場合は、新しい picocom ペインを起動しない。従来通り stdout に UART を混ぜたい場合は `--no-tmux` を付ける。

`--uart-log file.log` で UART 出力をファイルにも保存可能。

## トラブルシューティング

### U-Boot が blkmap を実行しない

`boot-j293.bin` が古い可能性がある。payloadを強制再生成する：

```bash
python3 projects/aarch64-apple-limine-full/tools/deploy_m1n1_usb.py \
  --payload-build always
```

### chainloadされるm1n1が古い

`build-uboot.sh`は固定済みsourceから`m1n1/build/m1n1.bin`をビルドし、
同じbinaryをouter chainloadとinner guest payloadに使用する。手動確認する場合：

```bash
python3 projects/aarch64-apple-limine-full/tools/apple_boot_payload.py check \
  --project projects/aarch64-apple-limine-full \
  --machine j293
```

### Mac が proxy mode に入らない

`nvram boot-args=-v` と `csrutil disable` が必要。1TR から実行。

### デバイス名が見つからない

macOS ではシリアル番号が含まれる：`/dev/cu.usbmodem<serial>1` (proxy), `/dev/cu.usbmodem<serial>3` (vUART)。`ls /dev/cu.usbmodem*` で確認。
