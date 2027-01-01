# Sonatina Desktop · 練唱、錄音、修音與本機作曲

[English](../../README.md#english) · [简体中文](zh-Hans.md) · **繁體中文** · [日本語](ja.md) · [한국어](ko.md) · [Deutsch](de.md) · [Español](es.md) · [Français](fr.md) · [Português (Brasil)](pt-BR.md)

[**下載 Windows x64 可攜版**](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip) · [SHA-256](https://github.com/Limburgite/Sonatina-Public/releases/tag/v0.1.4) · [ACE Music](https://acemusic.ai)

Sonatina 將練唱、錄音、音高編輯與多軌混音整合在同一份專案。可以先聽原唱提示，循環練習困難的樂句，再比較原始錄音和修正後的版本。也可以輸入自己的歌詞，讓本機模型產生歌曲草稿。

![多軌時間軸、聲道控制與增益自動化](../images/arrange.png)

## 開始使用

將 ZIP 完整解壓縮至可寫入、路徑較短的 NTFS 資料夾。開啟 **Sonatina.exe** 即可錄音、編輯與匯出。預設格式為 24 位元、48 kHz WAV。建議使用有線耳機與實體麥克風，避免揚聲器的聲音混入錄音。

需要作曲時，先關閉程式，執行 **Setup-Flash.cmd**。閱讀 [ACE Music 使用條款](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE) 後，若同意請輸入 `YES`，按 Enter 採用建議設定。首次須下載約 8.59 GB 的模型檔案及執行環境，建議預留 22 GB。中斷後可續傳。安裝完成後，可直接開啟主程式離線作曲。

## 工作流程

- **練唱**　匯入人聲、伴奏與 LRC 或 SRT 歌詞。調整音調與速度，逐句循環或重錄。原唱音量只控制監聽。音準、節奏、穩定度、氣息及完整度共同決定評分。
- **修音**　以原唱旋律為參考，自動調整音高。也可拆分與合併音符、調整滑音、漂移與時值。先比較乾聲，再逐一開啟效果。
- **多軌編輯**　移動或分割片段、調整淡入淡出，為各軌設定增益、聲像、效果傳送與自動化。匯出時保留殘響尾音。
- **創作**　選擇純音樂或手動填詞，每行一句。以 `[verse]`、`[chorus]` 標示段落。設定時長和版本數，試聽後儲存。自動作詞需另裝 Gemma 4 E4B。

![手動填詞與作曲參數](../images/compose.png)

## 技術與限制

Rust 音訊引擎將錄音與監聽分開。即時修音使用兩條延遲訊號交互淡化，離線修音依音高週期重疊相加。Flash 先產生音樂標記，再經擴散模型及頻譜解碼輸出 48 kHz 立體聲。歌詞辨識需另裝 Qwen3-ASR 1.7B，人聲分離需 HTDemucs 和 ONNX Runtime。MP3、AAC、ALAC 等格式需 FFmpeg。

桌面測試 966 項通過、47 項預設略過。另行執行的 9 項引擎測試與 9 項安裝測試均通過。合成高音在混響、噪音和伴奏串音下，處理後仍有 25.5% 的靜音音框出現音高誤判。獨立人聲通路以 3 ms 週期模擬的平均延遲為 7.76 ms。實際裝置需另外量測。模型齊備的測試環境產生 60 秒歌曲約用 56 秒，CPU 模式可能慢許多。

[安裝與編譯](../setup.md) · [架構圖](../architecture.md) · [測試數據](../validation.md) · [已知限制](../limitations.md)

[Apache-2.0](../../LICENSE) · [NOTICE](../../NOTICE) · [Claude / ChatGPT / Gemini](../../CONTRIBUTING.md)
