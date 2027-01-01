# Sonatina Desktop · 歌唱練習から録音、ピッチ編集、作曲まで

[English](../../README.md#english) · [简体中文](zh-Hans.md) · [繁體中文](zh-Hant.md) · **日本語** · [한국어](ko.md) · [Deutsch](de.md) · [Español](es.md) · [Français](fr.md) · [Português (Brasil)](pt-BR.md)

[**Windows x64 版をダウンロード**](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip) · [SHA-256](https://github.com/Limburgite/Sonatina-Public/releases/tag/v0.1.4) · [ACE Music](https://acemusic.ai)

Sonatina は、歌の練習とボーカル制作を一つのプロジェクトで進められる Windows アプリです。ガイドボーカルを聴きながら録音し、気になるフレーズだけを録り直せます。自作の歌詞を使った楽曲やインストゥルメンタルの生成にも対応します。

![ボーカル、伴奏、コーラスとゲインのオートメーション](../images/arrange.png)

## 最初の操作

ZIP を書き込み可能な NTFS フォルダーにすべて展開します。**Sonatina.exe** を開くと、録音・編集・書き出しができます。初期設定は 24 ビット、48 kHz の WAV です。録音には有線ヘッドホンと物理マイクを推奨します。

作曲にはアプリを閉じて **Setup-Flash.cmd** を実行します。[モデルの使用条件](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE) に同意する場合は `YES` と入力し、Enter キーで推奨構成を選びます。モデル約 8.59 GB と実行環境をダウンロードします。空き容量は 22 GB を確保してください。中断後は同じファイルから再開できます。導入後はオフラインで作曲できます。

## 制作の流れ

1. **歌唱**　伴奏と歌声を読み込み、LRC または SRT の歌詞を合わせます。キーとテンポを調節し、音程の軌跡を見ながら一節ずつ練習します。ガイドはモニターに送られます。スピーカーの音はマイクに回り込むことがあります。
2. **補正**　基準旋律に合わせた自動補正と、音符単位の分割、結合、ピッチの揺れ、移行時間の調整が可能です。子音やビブラートを原音と聴き比べてください。
3. **ミックス**　クリップの移動、分割、トリミングを行い、ゲイン、パン、センド、インサートとオートメーションを設定します。エフェクトの残響を含めて書き出せます。
4. **作曲**　曲調や楽器を指定し、インストを選ぶか、AI 作詞をオフにして一行に一節ずつ入力します。`[verse]` や `[chorus]` で構成を指定し、複数の候補を試聴できます。

![歌詞とアレンジを指定する作曲画面](../images/compose.png)

## 仕組みと検証結果

Rust のオーディオエンジンは録音とモニターを分離します。リアルタイム補正は二つの遅延信号をクロスフェードし、録音後の編集にはピッチ同期重畳加算法を使います。Flash は音楽トークンを拡散モデルとデコーダーで 48 kHz ステレオに変換します。作詞には Gemma 4 E4B、歌詞認識には Qwen3-ASR 1.7B、音源分離には HTDemucs と ONNX Runtime、追加コーデックには FFmpeg を別途用意します。

通常テストは 966 件合格、47 件は既定で対象外です。追加のエンジン試験 9 件とインストーラー試験 9 件も合格しました。独立したモニター経路を 3 ms 周期で模擬した平均遅延は 7.76 ms です。高音に残響、雑音、伴奏の回り込みを加えた合成試験では、処理後も無音フレームの 25.5% に音程を誤検出しました。単一の GPU 環境では 60 秒の曲の生成に約 56 秒かかりました。機器や負荷によって結果は変わります。

[導入とビルド](../setup.md) · [処理の流れ](../architecture.md) · [測定結果](../validation.md) · [制約](../limitations.md)

[Apache-2.0](../../LICENSE) · [NOTICE](../../NOTICE) · [Claude / ChatGPT / Gemini](../../CONTRIBUTING.md)
