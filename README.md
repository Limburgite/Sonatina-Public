# Sonatina Desktop · 电脑 K 歌、实时修音与本地 AI 作曲

**Sonatina 是一款面向 Windows 的开源歌唱练习与人声制作软件。** 戴上耳机，你可以跟着原唱练习音准，听见带混响或实时音高校正的自己，录下未经耳返修饰的演唱，再从一处抢拍、一个走音的长音开始，把整首歌修到满意。录音、歌词、参考旋律、修音编辑和多轨混音都保存在同一首歌的工程里。

它也能从创作开始。输入编曲要求，选择纯音乐，或填入自己写的歌词，用 [ACE Music](https://acemusic.ai) v1 Flash 在本机生成 48 kHz 立体声草稿。你可以保留喜欢的开头，重写后半段，将合适的版本带回 K 歌页，再用自己的声音重新演唱。

**Sonatina is an open-source Windows app for karaoke, vocal recording, headphone monitoring, live pitch correction, multitrack editing and local AI music generation.** [Read the English guide](#english) · [See all nine languages](#languages)

[**下载 Windows x64 便携版 · 22.6 MB**](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip)　[下载页与校验值](https://github.com/Limburgite/Sonatina-Public/releases/tag/v0.1.4)　[中文入门](docs/languages/zh-Hans.md)　[技术架构](docs/architecture.md)　[测试数据](docs/validation.md)　[使用限制](docs/limitations.md)

**下载内容**　便携包包含桌面编辑器、命令行工具、嵌入式 Python 和 Flash 安装工具。首次作曲需联网下载约 8.59 GB 模型文件及运行库。自动作词、歌词识别、人声分离和 FFmpeg 还需另行配置。[查看组件清单](#install)

[简体中文](docs/languages/zh-Hans.md) · [繁體中文](#zh-hant) · [English](#english) · [日本語](#ja) · [한국어](#ko) · [Deutsch](#de) · [Español](#es) · [Français](#fr) · [Português do Brasil](#pt-br)

![Sonatina 电脑 K 歌界面，左侧是目标音与同步歌词，右侧对比录音和修音后的音高曲线，下方显示逐项评分](docs/images/sing.png)

*图中使用演示工程。左上为原唱提示和耳返控制，右侧可比较原声与修音效果，底部可以查看本次演唱的分项结果。*

## 从你的目标开始

[下载与安装](#install) · [实测与局限](#evidence) · [常见问题](#help) · [技术架构与贡献](#build) · [多语言指南](#languages)

| 想完成的事 | 从哪里开始 | 能得到什么 |
|---|---|---|
| 在电脑上唱 K、练音准 | [演唱与练习](#sing) | 升降调、变速、逐句循环、实时音高与录音评分 |
| 戴耳机听到自己的声音 | [麦克风耳返](#monitor) | 独立的伴奏、原唱和人声监听音量，五种监听预设 |
| 边唱边自动修音 | [实时音高校正](#live-tuning) | 可调响应速度、自然度、音阶与参考旋律，可保留修音副轨 |
| 解决耳返延迟、重影或断音 | [音频设备与延迟检测](#latency) | 检查设备周期、缓冲、声学往返与系统音效 |
| 只重唱一句，或只修一个音 | [单句重录](#sing) · [逐音编辑](#edit) | 保留其他段落，调整局部音准、时值和音色 |
| 剪掉一段杂音，让副歌更突出 | [多轨编辑与混音](#mix) | 片段编辑、音量自动化、效果链、和声与叠唱 |
| 制作伴奏、提取人声或同步歌词 | [音源分离与歌词](#stems) | 从音频或视频提取片段，生成分轨，导入或调整带时间戳的歌词 |
| 把歌词谱成歌、做纯音乐或改编 | [AI 作曲与作词](#compose) | 手动填词、可选自动作词、多版本试听、参考旋律与局部重写 |
| 保存无损音频或把旋律带入其他软件 | [导出与分享](#export) | WAV、FLAC、可选 ALAC、多轨素材、MIDI、LRC 和局域网传输 |

<a name="install"></a>

## 下载与首次使用

从 [GitHub Releases](https://github.com/Limburgite/Sonatina-Public/releases/latest) 下载名称中带 **Windows-x64** 的 ZIP。页面下方的 Source code 是供开发者编译的源码。社区程序尚未做代码签名，建议核对页面提供的 SHA-256。请把整个 ZIP 解压到路径较短、可写入的 NTFS 文件夹。

| 安装范围 | 可用功能 | 需要的文件 |
|---|---|---|
| 直接打开 **Sonatina.exe** | 导入已有分轨或录音、耳返、实时修音、录后编辑、混音、原生无损导出 | 便携包内的程序。完整跟唱与评分还需要合适的伴奏和人声参考 |
| 首次运行 **Setup-Flash.cmd** | 用描述生成纯音乐，给自填歌词谱曲，生成歌曲版本 | 约 8.59 GB 的 Flash 模型文件，加上对应的 PyTorch 和 Python 依赖 |
| 单独配置歌词工具 | 自动生成词稿、从人声识别歌词 | 作词使用 Gemma 4 E4B 与 llama.cpp，识别使用 Qwen3-ASR 1.7B Q8_0 及配套投影文件 |
| 单独配置分离工具 | 从一首混好的歌提取人声、伴奏或四个分轨 | HTDemucs 模型包和 ONNX Runtime |
| 单独配置编解码器 | 扩展输入格式，导出 MP3、AAC、ALAC 和部分高采样率 FLAC | 支持对应编解码器的 FFmpeg |

**第一次作曲**请先关闭主程序，双击 `Setup-Flash.cmd`。阅读模型使用协议第 5 节及附件 A，同意后输入 `YES`，按回车采用建议配置。安装时预留 22 GB 空间。安装器提供 CPU、CUDA 12.8 和 CUDA 13.2 三种选择，校验下载内容，并在所选设备上测试基础运算。中断后可再次运行。安装成功后程序会启动。之后直接打开主程序即可离线作曲。

**为什么分别下载？** Flash 的单个 DiT 文件约 5.88 GB，超过 [GitHub Releases 单个附件须小于 2 GiB 的限制](https://docs.github.com/en/repositories/releasing-projects-on-github/about-releases)。安装器按所选硬件获取运行库和[指定版本的模型文件](setup/flash-lock.json)，可复用已校验文件。只使用录音和编辑功能时，无需下载这些内容。安装完成后请保留程序旁边的 `models` 和 `acestep-runtime` 目录。

没有独立显卡也可以先用编辑和录音功能。CPU 作曲可能需要较长时间。AMD 和 Intel 显卡用户可在这套安装工具中选 CPU。安装工具不会自动部署实验性的 Vulkan 加速环境。参阅[运行库、模型文件布局与排错](docs/setup.md)。

<a name="sing"></a>

## 01　K 歌、跟唱与音准训练

### 选合适的调，再开始录音

- **音域测试**分三步采集舒适音、低音和高音，约需一分钟。歌曲有可分析的旋律时，可以查看音域是否合适、偏高、偏低或跨度太大。高音唱不到时，先试降调。若整首歌跨度已经超过个人音域，单纯移调可能顾此失彼。
- **原唱开关**决定是否在耳机里播放示范人声。可以先开原唱熟悉节奏，再关掉原唱独唱。已有的参考旋律仍可用于音高提示和评分。支持上下各 6 个半音，伴奏和原唱一起变化。
- **实时音准**把参考音、当前演唱的音高与偏差放在同一时间轴上。横向看进拍和拖拍，纵向看音高。100 音分等于一个半音。没有稳定基频的换气和清辅音不一定显示连续轨迹。

### 练一句、录一遍、补一句

| 操作 | 适合什么情况 | 录音如何处理 |
|---|---|---|
| 正常录音 | 希望把整遍演唱带入修音页 | 以歌曲时间轴保存本次演唱 |
| 单句或多句循环 | 副歌进拍不稳、换气位置不熟 | 点击一句，按住 Shift 扩展或拖选。逐轮练习、评分，不保存循环音频 |
| 变速练唱 | 先唱清快句，再逐渐恢复原速 | 速度可在 70% 到 130% 之间调节，保持音高。非原速属于练习，不写入正式录音 |
| 单句重录 | 整遍满意，只想换掉其中一句 | 先有完整录音，恢复该录音的调和 100% 速度。听约两秒前奏提示，唱完后在句边附近交叉淡化衔接 |

单句重录会寻找句子两端较安静的位置，用约 30 ms 的交叉淡化减轻拼接声。提前停止或没有录到有效声音时，保留原录音。若只差一个音，也可直接进入[逐音修正](#edit)。

### 评分怎样读

评分对照演唱与参考旋律，分别观察音准、节奏、稳定度、气息与完整度。基础权重依次为 **50%、18%、10%、10%、12%**。程序先对齐乐句，允许相隔八度演唱，也会考虑设置的移调。覆盖不足或缺乏可靠参考时，部分结果可能空缺。气息是声学估计，分数只能用于练习反馈。

如果前奏或间奏里出现了“应该唱”的目标音，先独听分离出来的人声，检查是否残留乐器。如果自己没唱却出现了麦克风音高，先检查输入设备、外放串音与系统回录。这两种情况需要分别排查。

<a name="monitor"></a>

## 02　麦克风耳返与人声监听

打开右上角的 **控制台 → 音频**，选好麦克风和耳机。切换至 **混音**，先把耳返音量调低，开启麦克风，再打开「耳返」。从「干声」开始，逐步加大自己的声音，最后调伴奏和原唱提示。三个推子都有独立的电平指示。

```mermaid
flowchart LR
  Mic["麦克风输入"] --> Capture["演唱信号"]
  Capture --> Dry["原始演唱录音"]
  Capture --> Live["耳返通路"]
  Live --> Tune["可选实时修音"]
  Tune --> FX["耳返预设与混响"]
  FX --> HP["耳机输出"]
  Music["伴奏"] --> HP
  Guide["原唱提示"] --> HP
  Ref["参考旋律"] -.-> Tune
  Ref -.-> Score["音准与逐句评分"]
  Dry --> Score
  Dry --> Print["可选修音副轨"]
  Ref -.-> Print
  Print --> Studio["录后多轨工程"]
  Dry --> Studio
```

| 控制 | 听感与用途 | 是否改变原始录音 |
|---|---|---|
| 伴奏 | 调整背景音乐，给歌声留出空间 | 不会把伴奏直接写入麦克风录音 |
| 原唱提示 | 只听示范，或关掉原唱自己唱 | 提示声不直接混入演唱录音和成品 |
| 耳返音量 | 调整自己在耳机里的响度 | 不改变麦克风输入增益 |
| 耳返预设 | 干声、KTV、录音棚、悠远、空灵 | 预设仅供监听，录后可重新选择效果 |
| 混响 | 调整空间感和回声量，设为 0 可关掉这部分空间效果 | 原始录音保持独立 |
| 实时修音 | 打开后听到校正的音高，关闭后便于检查实际演唱 | 默认保留原声，另有可选副轨 |

监听预设组合了均衡、轻度压缩和空间效果。切换时两条效果链约用 40 ms 交叉淡化，旧预设的混响可以自然衰减。这里的 40 ms 是切换过程的时长。空间效果与主声并行，不能用这段时长推算耳返总延迟。

**听到两层自己的声音**时，检查声卡的硬件直通、系统的麦克风监听和 Sonatina 耳返是否同时开启。只保留一条需要的监听路径，再判断延迟。外放的伴奏和原唱仍可能通过空气进入麦克风，戴耳机可以降低这种串音。

<a name="live-tuning"></a>

## 03　实时修音 · 边唱边听校正效果

在 **控制台 → 混音** 中单独开启「实时修音」，再到 **修音参数** 设置细节。只打开修音开关、没有开启麦克风和耳返时，界面会显示就绪。开始监听后才能听到效果。实时修音使用 Sonatina 自带的人声信号处理算法，无需另装商业修音插件，也不需要加载作曲模型。

### 三种修正方式

| 模式 | 目标音从哪里来 | 适用场景 |
|---|---|---|
| 自然修正 | 估计演唱的音高中心，结合音阶判断目标，尽量保留短时变化 | 抒情、长音、带有自然颤音的演唱 |
| 快速修正 | 更快贴近候选音，默认响应更短、保留的细微波动更少 | 需要清楚阶梯感的电子人声，或快速对照音高 |
| 跟随原唱 | 依据播放位置查找可靠的原唱旋律，允许跨八度演唱 | 音程不熟或容易偏离副歌旋律时。参考缺失或相距过远时，程序会减少干预或保留原声 |

不用跟随原唱时，可以在**半音阶、自动、大调、小调、自定义**之间选择。自动识别不出调性时会退回半音阶。跟随原唱时停用音阶限制，避免两个目标同时牵引同一个音。唱和声或自由改编时，先试自然修正和自己选择的音阶。

### 强度、自然度与速度如何搭配

| 参数 | 控制范围 | 调整后听什么 |
|---|---|---|
| 修音强度 | 0–100% | 决定整体偏差向目标靠近多少。持续唱高 20 音分时，75% 强度的合成测试约剩 5 音分偏差 |
| 修音速度 | 1–200 ms | 决定校正响应的快慢。数值越小，音高贴向目标越快。很快的响应可能让滑音出现阶梯感 |
| 自然度 | 0–100% | 决定颤音、滑音等短时起伏保留多少。长音大体准确但颤音变平时，先提高自然度 |
| 音准容差 | 0–50 音分 | 目标附近允许的偏差。只想修明显跑调时可适当扩大 |
| 过渡时间 | 0–150 ms | 换到新目标音前的确认时长。相邻音之间反复跳动时可增加，快句跟不上时再减小 |
| 共振峰保护 | 开关 | 尝试保留元音发声的音色特征。用同一个长音反复开关对比，避免大幅移调后音色失真 |
| 保留修音副轨 | 录音前选择 | 完整录音结束后生成默认静音的修音副轨。进入多轨界面独听比较，评分仍然使用原声 |

**强度和自然度可以同时开高。** 例如，一个长音的中心整体偏高，但颤音本身很好听。可以用较高强度把中心拉近，再用较高自然度保留中心附近的起伏。算法还会考虑音高可信度、偏差范围和目标切换，因此大偏差不能直接按百分比换算。

**建议先做一次十秒对照。** 选择「自然修正」，以强度 75%、速度 18 ms、自然度 75%、过渡 18 ms 起步。先唱一个平稳长音，再加颤音，最后唱两个相邻音。每次只改一个参数。想判断自己的真实音准，可以临时关掉实时修音，或在录后独听原始轨。

<a name="latency"></a>

## 04　耳返延迟、声卡驱动与录音对齐

**控制台 → 音频**可以选择输入输出设备、驱动方式和缓冲大小，应用设置后查看实际采用的音频路径。可用项取决于声卡和驱动，包括自动、共享模式、独占模式、系统兼容方式，以及已安装的 ASIO 驱动。切换设备可能暂时关闭麦克风，建议在录音前设置。

| 修音处理档位 | 算法基准延迟 | 使用取向 |
|---|---:|---|
| 现场 | 5 ms | 优先跟手，适合对监听延迟敏感的演唱 |
| 低延迟 | 10 ms | 在响应和处理余量之间折中 |
| 高质量 | 18 ms | 增加处理余量，优先比较音色和稳定性 |

上表只列[实时修音算法内部的基准值](crates/ams-engine/src/deck/live_tune.rs)。声音要先被麦克风采集，经过驱动、缓冲和处理，再由耳机播放。设备周期、系统降噪、耳机音效和无线传输均可能增加等待。即使选择 5 ms，整条路径也可能明显更长。

### 三种容易混淆的操作

1. **延迟测试**用于测量设备与声学往返。暂停播放，关掉耳返，打开麦克风。取下耳机、调低音量，再将耳机靠近麦克风。开始后会播放两声短音，不保存录音。测量不包含实时修音处理。
2. **「检测耳返」** 在打开歌曲、停止录音和处理任务后使用。它比较设备支持的几种通路，查看实测延迟、音量和拖尾。可采用推荐方式。某些原始麦克风路径也会保留更多环境声。检测报告可能包含本机设备信息，公开反馈前请先脱敏。
3. **对齐校正**用于把录音在歌曲时间轴上的位置调准。若每句都稳定晚一点，可以校正后重新评分。它不会让已经经过声卡和耳机的声音更早传到耳边。

| 现象 | 建议按顺序检查 |
|---|---|
| 一开耳返就明显滞后 | 改用有线耳机，关实时修音做一次干声对照，再运行「检测耳返」。核查系统降噪和耳机音效 |
| 平时很快，偶尔破音、爆音、断一下 | 观察断音计数，逐档增大缓冲。关闭占用大量 CPU 或 GPU 的任务，再比较同一段演唱 |
| 只有打开修音后才听到异常音色 | 对比现场和高质量档，降低强度，提高自然度，核实音阶与参考旋律。只保留一条监听线路 |
| 录音回放整体错拍 | 检查歌词时间、伴奏起点和录音对齐。先确认所有乐句是否偏移同样的时长 |

<a name="edit"></a>

## 05　自动修音、专业人声编辑与和声

### 先确定目标，再决定修多少

录音后可在「原声、全自动、自然、录音室、电子」之间试听。也可以导入已录好的人声。**原声**关闭的是音高校正，人声处理和音量平衡仍可生效。要做完全干净的对比，连同人声处理、额外音轨和效果一起旁路。

- **原唱旋律**适合希望跟原曲一致的演唱。有效参考不足 5 秒时，录后处理可退回歌曲调式音阶。
- **调式音阶**允许在大调、小调、五声等音阶内寻找目标，适合即兴、改编和原唱不清晰的素材。
- **最近半音**适合不希望锁定调性的录音。如果已经唱到了相邻音附近，最近的半音可能和你想唱的音不同，需要逐音检查。
- **对齐原唱**处理的是音符位置和时长。可限定最多移动多少，也可只处理选中的音，保留其他乐句的节奏。

### 像编辑音符一样修改演唱

进入「专业调整 → 逐音修正」，对照原始音高、处理后曲线与原唱旋律。选中音符可以切换自动、手动或不修，调节目标音高、微调、颤音、漂移、过渡、位置、长度、音量及音色。齿音保护会尽量保留擦音和换气，减少把无音高成分一起拉动产生的杂音。

| 需要处理的问题 | 操作建议 |
|---|---|
| 一个音里实际唱了两个音 | 把光标放在音高转折处，按 `S` 拆分，再分别修正。也可按住 Ctrl 点击音符 |
| 一个长音被切成好多小段 | 选中相邻音并合并，调轻漂移修正，试听延音和收尾 |
| 整句只错一个字 | 定位下一处偏差，单独调整目标音与音分。按住 Shift 点击可多选 |
| 一句唱早了，其他句子都准 | 只选需要调整的音符，移动或应用局部对齐。需要时还原时间，不牵动其他句子 |
| 想听清修前修后的差异 | 循环选区，按 `B` 切换原始与处理后。用 `Ctrl+Z` 撤销、`Ctrl+Y` 重做 |

录后处理采用音高同步重叠相加，将人声波形按基频周期切成短片段，再按目标音高重叠合成。改动越大，对基频估计和过渡的要求越高。遇到电流感、颤动或类似卡带的声音，先听无效果的单轨，再逐个打开修音、压缩、齿音处理和空间效果。

### 人声处理链和伴唱

- **降噪、低切、噪声门**分别处理稳定背景噪声、低频振动和停顿处的底噪。可供学习的停顿过少时，降噪可能不处理。噪声门太强会削掉轻声的字头或字尾。
- **均衡、压缩和齿音处理**用于平衡频段与动态。先调人声音量，再用压缩控制峰值，最后检查齿音。可调整压缩阈值、比例、启动和释放时间。
- **混响和延迟**可控制空间大小、预延迟、阻尼、回声间隔及反馈。成品中的效果与演唱时的耳返效果分开设置。
- **和声与叠唱**支持按调性生成高三度、低三度或高五度的和声。叠唱通过细微的时间和音高差增加厚度。可调整音量和声像，逐轨比较后再加入主唱。

<a name="mix"></a>

## 06　多轨编排、片段剪辑与自动化

![Sonatina 多轨混音，左侧是各轨静音和独听，中间是可编辑波形，右侧是选中声道的参数，下方是自动化曲线](docs/images/arrange.png)

多轨界面使用同一条时间轴显示人声、伴奏与附加音轨。左侧可以静音或独听某一轨，中间通过波形定位，右侧分为混音、FX 和延迟返回。选中不同通道时，右侧参数会随之变化。底部自动化区域用于让同一轨在歌曲不同位置采用不同的设置。

| 操作 | 可以怎样使用 |
|---|---|
| 导入、复制和分割 | 加入和声、另一遍录音或独立乐器。复制同一片段后可以单独调整位置与参数 |
| 移动与裁剪 | 起点决定片段在时间轴上何时出现，源偏移决定从原文件哪里开始读，长度决定播放多长。拖动边缘裁剪，按住 Shift 临时关闭吸附 |
| 选段编辑 | 在波形上拖出范围，试听选区，只降低这一段的增益，或删除、恢复该选段。相邻轨道的时间保持不变 |
| 淡入、淡出与交叉淡化 | 处理切口、换气和衔接。两段音频首尾重叠时可以使用等功率交叉淡化 |
| 音量、声像与效果发送 | 将主唱置中、伴唱分布在左右声道。多个通道可向延迟效果发送不同的量，再统一调整返回 |
| 自动化 | 在时间线上写入增益、声像、发送量的控制点。可以只让副歌更响，或只让句尾进入回声 |
| 插入效果 | 使用带中心频率、Q 值和增益的峰值均衡器、低切滤波、驱动和立体声宽度。用旁路比较处理前后 |
| 版本与母带 | 对比不同的编辑和混音，检查轨道电平与母带峰值上限，再试听整首成品 |

**例如，只压低一句里的爆破音。** 独听人声，拖选该音节前后的波形，循环试听，逐渐降低选段增益。若问题只存在于低频，也可以比较低切效果。切回全曲，确认没有误伤相邻的字。想彻底去掉该段声音时再使用「删除选段」。源文件与工程中的编辑记录分开保存。

当前的[编排数据结构](crates/ams-app/src/song/arrangement.rs)支持最多 16 个附加音轨层，每通道最多 8 个插入模块、256 个自动化点。通道里使用内置效果。需要通用第三方插件宿主、完整乐谱排版或其他数字音频工作站的专有工程格式时，可以导出音频和 MIDI 继续制作。

<a name="stems"></a>

## 07　人声分离、伴奏提取与同步歌词

### 一首混好的歌，还是已经分开的音轨？

- **已经有原始分轨**时，直接导入人声和伴奏，可减少二次分离造成的失真。把鼓、贝斯等单独素材加入时间轴后，也可以逐轨控制。
- **只有整首混音**时，配置 HTDemucs 和 ONNX Runtime 后，可拆成人声与伴奏，或拆成人声、鼓、贝斯和其他乐器四轨。「其他」中仍可能同时包含吉他、钢琴和弦乐。单独提取每一种乐器的准确性没有保证。
- **只要一段**时，在提取页打开支持的音频或视频，设置起点、终点、淡入和淡出。根据已安装组件选择全部声音、只要配乐或只要人声。容器能被选中不代表其中的音频编码一定受支持。
- **反复处理同一首歌**时，分离结果会连同来源与参数保存在工程中。满足复用条件时可直接使用已有结果。混响、和声、长音乐器可能污染参考旋律，重要段落建议独听核对。

### 歌词可以从哪里来

| 手头的材料 | 推荐流程 |
|---|---|
| 有时间戳的 LRC、SRT | 在「编辑歌词」中导入，先核对开头和结尾，再定位明显偏移的句子。LRC 可使用 `[mm:ss.xx]` 时间标签 |
| 只有纯文本或 TXT | 每行一句粘贴，按旋律排时间，或边听边打拍。可以只补缺失的时间，在播放位置设置单句起点 |
| 歌词正确，时间不准 | 使用仅对时或手动调整。按句以 0.1 秒为步长微调。自动匹配证据不足时保留原时间 |
| 没有歌词 | 配置 Qwen3-ASR 1.7B Q8_0 后，从人声识别词稿。逐句核查重复段落、专有名词、拖腔和伴奏间奏，再采用并保存 |

演唱时可以显示逐字高亮和读音辅助，包括中文拼音、日语罗马字和韩语罗马字。简繁转换只改变文字，不重新安排时间。编辑完成可导出 LRC。整句同步和逐字时刻的准确程度取决于输入数据与对齐结果，建议在副歌重复、长间奏后的第一句重点复核。

<a name="compose"></a>

## 08　本地 AI 作曲、自动作词与旋律参考

![ACE Music v1 Flash 本地作曲。左侧填写风格和歌词，右侧管理生成记录，底部选择导出格式](docs/images/compose.png)

### 作曲模型和作词模型分别做什么

**当前电脑版使用 [ACE Music](https://acemusic.ai) v1 Flash 生成音乐，默认使用独立的 Gemma 4 E4B 生成歌词文本。** Flash 内部也有语言模型，负责音乐计划、可选 ABC 曲谱和音乐标记。桌面程序把用户填写或作词工具生成的歌词作为条件传给 Flash。作词工具通过 llama.cpp 运行，当前[权重清单](scripts/lyric_model.json)指定约 4.22 GB 的 4 位 GGUF 文件。歌词识别负责把已有演唱转换成文字，使用另一套 Qwen3-ASR 工具。

| 想做的任务 | 界面操作 | 模型依赖 |
|---|---|---|
| 纯音乐或无主唱伴奏 | 填写风格、乐器与速度感，选择「纯音乐」 | Flash |
| 给自己的词谱曲 | 选择「有歌词」，关闭「AI 作词」，每行填一句，点击「按词作曲」 | Flash |
| 只生成一份歌词草稿 | 开启「AI 作词」，明确主题和语言，选择「生成词稿」，查看后采用或撤销 | 独立作词工具 |
| 输入要求后自动写词并作曲 | 安装两套组件，开启「AI 作词」，输入描述，使用「智能创作」。程序先判断任务，需要时先写词，再交给作曲程序 | Gemma 4 E4B 与 Flash 依次工作 |
| 参考自己的已有旋律 | 先打开有可靠原唱旋律的歌曲，选择旋律改编，确认歌词与编曲要求 | Flash 和可用的参考旋律。重新作词时另需作词工具 |

**示例描述**可以写成「6/8 拍，约 76 BPM，温暖的原声流行编曲。主歌使用指弹吉他与近距离人声，副歌加入弦乐和轻鼓，尾声回到单把吉他」。想自己控制歌词时，用 `[verse]`、`[chorus]`、`[bridge]` 标示段落。只安装了 Flash 时，优先从纯音乐或手动填词开始。

### 可以控制哪些细节

- **描述和风格标签**可组合流派、情绪、乐器、演唱方式和速度感。高级参数可指定 BPM、调性、拍号和随机种子。拍号包括 2/4、3/4、4/4 和 6/8。
- **时长和曲谱**可交给模型决定，也可指定时长。请求接口接受 1–600 秒，描述和歌词合计上限为 4096 个字符。长作品对内存和运行时长要求更高。开启「先写 ABC 乐谱」通常会推迟首段声音出现。
- **多版本**可选择 1 到 4 个版本。不同种子依次生成，先完成的可以先试听。可以标记要保留的结果，清理未选版本。
- **从某处重写**先在波形上指定位置，保留前面的内容，再用新种子生成后半段。原版与新版可在相同位置对比。已有计划、歌词与总长度沿用原稿，不能用这个操作无限续长。
- **旋律改编与原唱混音**用途不同。旋律改编把提取的音高与节奏转换为 ABC 条件，不承诺复制原声或逐音还原。保留原唱人声并生成新伴奏时，需要可用的人声素材。只处理有权使用的录音、歌词与旋律。
- **试听与保存**取决于可用内存和渲染方式。有的配置可边写边听，有的需先完成音乐规划再渲染。可以停止任务、试听草稿、存为作品或用于 K 歌。空闲时可手动释放资源，Flash 工作进程默认约五分钟后退出。

```mermaid
flowchart TD
  A["主题、风格与参数"] --> B{"歌词来源"}
  B -->|"纯音乐"| E["Flash 作曲请求"]
  B -->|"自己填词"| C["歌词与段落标记"]
  B -->|"自动作词"| D["可选 Gemma 4 E4B"]
  D --> C
  C --> E
  R["可选旋律参考 · ABC"] --> E
  E --> F["音乐计划与每秒 25 个音乐标记"]
  F --> G["DiT 分窗处理"]
  G --> H["频谱解码与逆短时傅里叶变换"]
  H --> I["48 kHz 立体声草稿"]
  I --> J["试听、重写、导出或用于练唱"]
```

[智能创作调度](crates/ams-app/src/write/smart.rs) · [作词模型配置](crates/ams-app/src/lyric_model.rs) · [Flash 客户端](crates/ams-infer/src/compose.rs) · [PyTorch 推理实现](workers/acemusic/sonatina_acemusic.py)

<a name="export"></a>

## 09　音频导出、工程与附近分享

| 目标 | 可选格式与用途 |
|---|---|
| 交给其他软件剪辑 | WAV 支持 16 或 24 位 / 44.1 kHz、24 位 / 48 或 192 kHz、32 位浮点 / 96 kHz |
| 无损存档 | FLAC 或 ALAC 可选 16 或 24 位 / 44.1 kHz，以及 24 位 / 48、96、192 kHz。ALAC 和 192 kHz FLAC 需要 FFmpeg |
| 压缩分享 | 配置相应 FFmpeg 编码器后可选 MP3 320 kbps、M4A 封装的 AAC 256 kbps |
| 保留可编辑素材 | 分轨导出可分别保存人声、鼓、贝斯和其他轨。MIDI 可写出演唱旋律，选配同调的原唱旋律作为第二轨，按句写入歌词 |
| 跨设备练唱 | 导出 LRC 保留时间戳。局域网内打开「附近分享」，核对两端六位数字，确认后发送所选歌曲，接收方决定是否接收 |

工程混音以 48 kHz 为基础。导出更高采样率会重新采样，不会恢复源录音里已经缺失的细节。延迟与混响可能使成品比原始音频稍长。只要播放成品，分享导出的音频即可。要继续编辑，请关闭程序后备份完整的 `.amsproj` 工程目录，避免只复制元数据。

曲库、录音和模型推理在本机处理。安装器会向上游下载文件，检查更新会打开公开发行页面，附近分享会把选定的内容发送给对端。分享前请核对源素材和录音的使用权限，避免直接公开个人曲库、设备检测报告或完整日志。

<a name="evidence"></a>

## 10　实测数据与当前不足

| 测量对象 | 结果 | 怎样理解 |
|---|---|---|
| 公开版工作区 | 966 项通过，0 项失败，47 项默认跳过 | 其中 9 项引擎测试另行运行通过。安装器另有 9 项测试通过 |
| 合成音准检测 | 干净元音乐句正确帧 99.7%。高音叠加房间混响、噪声和伴奏泄漏时为 67.9%，抑制泄漏后为 94.8% | 正确帧要求音高误差小于 50 音分。困难场景下处理后仍有 25.5% 静音帧误报，不能把它直接当成真人演唱评分准确率 |
| 实时修音 | 偏高 20 音分的稳定输入，75% 强度下中位偏差约 5 音分。自然模式保留了测试信号约 ±35 音分的颤动 | 测的是音高轨迹。听感、音色和快速转音仍需试听 |
| 耳返时钟模拟 | 独立人声通路、输入输出周期各 3 ms 时平均 7.76 ms。另一个 2.7 ms 周期且调度迟到的场景，最大值 196.95 ms | 属于软件时钟模拟，真实声卡、无线耳机和麦克风要另外测量 |
| 可选组件实测 | 单次 GPU 生成 60 秒歌曲，生成阶段约 56 秒。4 线程 CPU 分离 16 秒素材约 8.5 秒 | 使用另配模型的测试环境。CPU 作曲可能需要数分钟甚至更久，公开安装器的两种 CUDA 组合仍需更多实机验证 |
| 工作区布局与格式 | 九种语言、三种尺寸、六种状态共 162 次几何检查。24 位 / 192 kHz 的 FLAC 与 ALAC 解码后 PCM 一致 | 布局覆盖有限，不能代表所有字体与缩放。导出一致性仅针对该测试素材 |

实际使用还可能遇到人声与乐器分离不干净、歌词听错或对时偏移、大幅修音的音色伪影，以及生成歌曲漏字、重复或偏离参考旋律等情况。建议先用短素材验证设备和模型，再开始长录音或长曲生成。

[完整方法与复现命令](docs/validation.md) · [已知不足和排查建议](docs/limitations.md) · [音准检测 81 行数据](docs/data/detector.csv) · [耳返 36 个场景](docs/data/monitor.csv) · [修音 25 组测试](docs/data/pitch.csv) · [逐目标测试汇总](docs/data/tests.csv)

<a name="help"></a>

## 11　常见问题与排查顺序

### 我只有一份录音，能从哪一步开始？

一份清唱录音足够用来检查音准、逐音编辑和处理音色。没有参考人声时，先选最近半音，或在知道调性的情况下选择音阶。保留一份原声做比较。如果手里只有伴奏，可以先录一遍，再按已知旋律修正。伴奏中的和弦往往同时包含多个音，无法可靠地代表主唱该唱哪一个音。

### 为什么打开原唱后能听见歌手，关掉以后目标音还在？

原唱音量控制耳机里的示范声，参考旋律用于显示音准、跟随修音和评分。关掉示范声后，仍然可以对照音高轨迹练习。想检查录音有没有混入伴奏，可以先让伴奏播放，保持安静几秒，再录一句，回放时只听原始麦克风轨。如果安静的几秒已有清晰伴奏，检查系统回录、音频接口的内部混音和耳机漏音。

### 为什么唱准了却只有某几句分数低？

先在原速下对齐第一句和最后一句。如果整个录音都偏后，检查录音对齐。如果只有个别乐句错位，检查歌词时间戳、乐句边界和参考音。若唱的是和声，或原唱同时有两个很响的人声，单旋律评分可能低估表现。建议用同一首歌、同一调和同一套输入设备观察多次练习的变化。

### 该先剪掉一段，还是先调音量？

根据想保留的内容决定。换气太响时可只降低选段增益，保留自然停顿。串进来的提示音可以删除选段，检查前后接缝。想把整段副歌的人声靠前一点，优先使用音量自动化。想让回声只出现在最后一个字上，可以把发送量在句尾推高，再在下一句前回落，同时保留延迟返回的尾音。

### 为什么安装器显示模型就绪，自动作词却不能用？

就绪状态对应当前检查的组件。先用纯音乐生成一小段，确认 Flash 的音乐生成流程可用。接着关闭「AI 作词」，用几行自己的词测试有歌词的作曲。最后检查[独立作词工具的目录和依赖](docs/setup.md#components)，再试「生成词稿」。这样可以把模型文件缺失、运行库异常、歌词生成失败和音乐渲染失败分别定位。

### 怎样检查安装是否完整？

下面两条命令分别在下载目录和解压后的程序目录中执行。第一条计算 ZIP 的校验值，请与[发行页](https://github.com/Limburgite/Sonatina-Public/releases/tag/v0.1.4)提供的文件对照。第二条核对已安装的 Flash 模型文件，不启动生成任务。即使校验通过，更长的作品仍可能受显存和系统内存限制。

```powershell
Get-FileHash .\Sonatina-Desktop-0.1.4-Windows-x64.zip -Algorithm SHA256
```

```powershell
.\ams.exe compose --verify
```

### 一次只改一个条件，怎样做有效对比？

| 场景 | 保持一致的条件 | 只改变一项 | 建议记录 |
|---|---|---|---|
| 耳返延迟 | 有线耳机、输入输出设备、缓冲 | 实时修音开关 | 延迟、断音次数、是否听见双声 |
| 修音音色 | 同一句原声、相同播放音量 | 自然度或强度 | 起音、长音中心、颤音和收尾 |
| 分离质量 | 同一段主唱和同一段间奏 | 原始混音与分离后独听 | 人声残留、乐器串音和混响尾部 |
| 作曲 | 相同风格、时长、歌词和运行环境 | 一个标签或随机种子 | 首段等待、总耗时、漏字、结构与节奏 |
| 导出 | 相同工程与母带设置 | 音频格式或采样率 | 解码后的时长、峰值、声道和尾音 |

<a name="build"></a>

## 12　技术架构、源代码与社区协作

桌面程序主要使用 Rust 编写。实时录音和监听需要在设备规定的时间内交付下一批样本。音频回调通过有界缓冲区交换样本，解码、分析和长时间的模型推理在其他任务中完成。电脑同时承担推理和录音时，系统负载仍有可能使回调错过截止时间。重要录音前可暂停生成，关闭多余的推理程序。

| 要了解的实现 | 代码入口 | 技术与职责 |
|---|---|---|
| 桌面界面和命令行 | [ams-app](crates/ams-app) · [ams-cli](crates/ams-cli) | egui、eframe 与 clap 负责界面、交互和命令参数 |
| 麦克风、耳返与设备时钟 | [ams-engine](crates/ams-engine) | CPAL、rtrb、Windows 音频路径，包含 WASAPI 与可用的 ASIO 路径 |
| 导入、导出与重采样 | [ams-media](crates/ams-media) · [ams-dsp](crates/ams-dsp) | Symphonia、Rubato、flacenc 和可选的 FFmpeg，负责编解码、采样率转换和信号处理 |
| 音准、评分、歌词与修音 | [ams-sing](crates/ams-sing) · [ams-tune](crates/ams-tune) | 基频估计、旋律对照、乐句评分、MIDI、逐音修改与经整理的 [OpenCC 数据](crates/ams-sing/data/opencc/README.md) |
| 工程、混音与分轨 | [ams-project](crates/ams-project) · [ams-render](crates/ams-render) · [ams-stems](crates/ams-stems) | 保存工程、跟踪素材、混合各轨和管理分离结果 |
| 模型与资源调度 | [ams-infer](crates/ams-infer) · [workers](workers) | ONNX Runtime 执行分离，PyTorch 执行 Flash 推理，独立工具承担作词和识别 |
| 局域网传输 | [ams-share](crates/ams-share) | 发现附近设备、确认传输和检查收到的工程 |

作曲任务通过逐行 JSON 在 Rust 主程序与 Python 工作进程之间传递请求、进度、错误和取消信号，音频通过文件交接。安装器通过指定版本和校验值管理 Flash 权重。程序会协调多个大型推理任务，减少争用。其他应用占用的内存和显存也会影响运行。

[音频与模型流程图](docs/architecture.md) · [上游组件和来源](docs/architecture.md#components) · [从源码构建及 CLI 示例](docs/setup.md#build) · [贡献指南](CONTRIBUTING.md)

**开源范围**　本仓库提供 Windows 桌面端源码。Sonatina 自有代码采用 [Apache-2.0](LICENSE)。请一并阅读 [NOTICE](NOTICE)、[第三方组件说明](docs/architecture.md#components)和 [ACE Music 模型使用协议](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE)。发布软件、部署模型服务与发行录音涉及的授权范围各有不同，请分别核对。

**反馈问题**　请在 [GitHub Issues](https://github.com/Limburgite/Sonatina-Public/issues) 说明版本、操作步骤、预期结果和实际结果。音频问题请附驱动类型、采样率、缓冲大小及是否开启耳返和修音。优先使用合成测试信号或有权公开的短素材。请先遮挡本机路径、设备标识、账户信息、曲库名称和通知内容。

<a name="english"></a>

## English · Record, tune and mix a vocal on Windows

Sonatina Desktop is an open-source karaoke and vocal production app for Windows x64. You can use it as a practice room, a multitrack editor or a local songwriting tool. The same project keeps the guide vocal, your microphone recording, note edits and mix settings separate. Start with a song you have permission to edit, or create a backing track from a description and sing over it.

[**Download the Windows x64 ZIP**](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip) · [Release and checksum](https://github.com/Limburgite/Sonatina-Public/releases/tag/v0.1.4) · [Installation](docs/setup.md) · [Signal flow](docs/architecture.md) · [Test data](docs/validation.md) · [Known limitations](docs/limitations.md) · [Other languages](#languages)

### Choose what to install

| Goal | Start here | Additional requirements |
|---|---|---|
| Record, monitor, tune and mix | Extract the whole ZIP to a short, writable NTFS path. Open `Sonatina.exe`. Try a vocal and backing WAV on separate tracks. | A microphone and preferably wired headphones. Guided scoring also needs a usable reference. |
| Write an instrumental or set your own lyrics to music | Close the app and run `Setup-Flash.cmd`. Review the [ACE Music terms](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE) and select a runtime. | Internet for first setup, 8.59 GB of model files plus dependencies. Reserve 22 GB free for installation. |
| Generate lyric drafts automatically | Install the [separate lyric writer](scripts/lyric_model.json). | Gemma 4 E4B GGUF and llama.cpp. Manual lyrics work with Flash alone. |
| Transcribe a performance or isolate stems | Follow the [optional component guide](docs/setup.md#components). | Qwen3-ASR 1.7B Q8_0 and its projector for transcription. HTDemucs with ONNX Runtime for separation. |

The 22.6 MB download contains the desktop app, CLI, embedded Python and Flash installer. Check the SHA-256 before opening these unsigned community binaries. Setup offers CPU and two NVIDIA CUDA options. AMD and Intel systems can select CPU. The installer does not configure experimental Vulkan acceleration. Once installed, the models can run locally without uploading a recording. Keep the runtime and model directories beside the program.

### Practice a difficult phrase

1. **Check the reference.** Audition the guide vocal on its own. If an instrument survives separation, its pitch may appear during a rest. Listen to the relevant passage before treating a missed target as a singing error.
2. **Choose a comfortable register.** The range test samples comfortable, low and high notes. Shift the key by up to six semitones in either direction. Your guide and backing move together. Turn down the guide whenever you want to test your memory of the melody.
3. **Loop, then record.** Select one line or extend the selection across several lines. Practice between 70% and 130% speed. Loops and tempo practice give feedback without saving a formal take. Return to normal speed and leave the loop for a full recording.
4. **Replace one line.** With a full take available, use **Re-record line** at the original take’s key and normal speed. Listen through the lead-in and sing the phrase. The editor looks for quieter boundaries and crossfades the replacement into the take.
5. **Read the breakdown.** The score combines pitch, timing, stability, breath and coverage. Pitch matching permits octave equivalence. A late phrase, missing reference or microphone picking up the backing can affect the result. Scores measure agreement with the reference and cannot assess artistic intent.

### Hear the performance while keeping a dry take

Select the microphone and headphones in **Console → Audio**. Open **Console → Mix**, lower the monitor fader and enable both the microphone and **Monitor**. Start dry. Balance the live voice, backing track and guide independently. Increase reverb only after you can hear consonants clearly. The guide and headphone effects stay out of the dry recording path. Loudspeakers or a loopback input can still introduce bleed.

**Live pitch correction** has its own switch. **Natural** aims to steady the center of each note while retaining vibrato. **Fast** follows pitch targets more aggressively. **Follow vocal** uses the reference melody during playback. When improvising a harmony, try a scale instead. To compare versions later, enable **Keep tuned track** before a full recording. The additional track starts muted. Your dry take remains available for scoring and editing.

| Pitch setting | What to listen for |
|---|---|
| Strength and Humanize | Strength pulls the pitch center toward the target. Humanize preserves short variations around that center. A long note can need more of both. |
| Retune speed and Transition | Retune speed changes the response to a target. Transition influences how quickly a new target is accepted. Try a held note and then two adjacent notes. |
| Tolerance and Preserve formants | Tolerance leaves small deviations alone. Formant protection aims to retain vowel color when pitch changes. Compare the same phrase at matched volume. |

**If monitoring feels late**, first disable live correction and compare dry monitoring through wired headphones. Avoid hearing the audio interface’s direct monitor and the software monitor at the same time. In **Console → Audio**, compare supported device paths and buffers. Try **Check monitor** before recording. Very small buffers can cause interruptions. The live processor’s 5, 10 and 18 ms settings describe internal processing. A physical round trip also includes capture, playback and driver buffering. **Latency correction** moves the recorded take on the timeline and cannot shorten the live headphone path.

### Edit the recording and deliver a mix

- **Tune one syllable.** Compare automatic correction against the dry performance. Under **Advanced → Note by note**, split a region at a pitch change or merge fragments of a sustained note. Adjust the target, fine pitch, drift, vibrato, timing and transitions. Check consonants after large shifts.
- **Repair a short section.** Solo the vocal, select the waveform around a loud breath and reduce its gain. For an unwanted sound, remove the selection and listen across both boundaries. Trim or move a clip using its timeline position, source offset and length.
- **Build a mix.** Pan supporting parts, add harmonies or doubles, shape a channel with EQ and automate its level. Raise the delay send on the last word of a phrase and bring it down before the next line. Let the return ring out. Listen to the end of the render for the effect tail.
- **Work with words.** Import timed LRC or SRT, paste one line per phrase or transcribe an isolated vocal. Check repeated choruses and the first line after a break. Save corrected timing as LRC. Pronunciation aids include Chinese pinyin and romanization for Japanese and Korean.
- **Export and back up.** A new profile defaults to 24-bit / 48 kHz WAV. Native FLAC settings are also available. ALAC, AAC, MP3 and 192 kHz FLAC need a compatible FFmpeg build. MIDI carries the melody and optional guide. To keep the project editable, close the app and copy the entire `.amsproj` directory.

### Compose offline with ACE Music v1 Flash

For a first test, choose **Compose → Instrumental**, enter a short description such as *Muted electric piano, brushed drums, slow 6/8, sparse bass, gradual build*, then select a short duration and one version. For vocals, choose **With lyrics**, leave **AI lyrics** off and supply one line per phrase. Use `[verse]` and `[chorus]` to mark sections, then choose **Set to music**.

With the optional writer installed, **Draft lyrics** lets you review the words first. **AI creation** can coordinate the writing and composition stages. Flash’s own language model plans the music and can generate an ABC score before the music tokens. The local worker renders stereo audio at 48 kHz. A reference melody supplies pitch and rhythm guidance. Words, arrangement and phrasing may vary.

Request one to four versions. Audition each result before changing the seed. To keep a good opening, choose a point on the waveform and regenerate the remainder. Check the transition, then save the version you prefer. Memory constraints can delay preview. A model file check with `.\ams.exe compose --verify` verifies the installed assets without attempting a full render.

### Read the results in context

The [validation report](docs/validation.md) records 966 passing workspace tests, 47 ignored by default and nine separate installer checks. Clean synthetic vowels reached 99.7% correct pitch frames in one phrase. With a high phrase, room sound, noise and backing leakage, the result fell to 67.9%. Bleed reduction recovered 94.8%, with false detections in 25.5% of eligible silent frames. These are frame statistics on generated test signals.

The [clock simulations](docs/data/monitor.csv) include a 7.76 ms mean on a separate voice stream with 3 ms device periods. A scheduling stress case reached 196.95 ms. On a separate model-equipped workstation a 60-second song took about 56 seconds in the generation stage. Four CPU threads separated a 16-second input in 8.5 seconds. These timings describe specific runs. The public installer still needs broader cold-download, CUDA and device coverage.

### Build, inspect and contribute

Install [Rust with the MSVC toolchain](https://rustup.rs/), Visual Studio C++ Build Tools, a Windows SDK and Git. Run these commands from the repository root. The optional installer test uses Python 3.12.

```powershell
cargo build --locked --release --workspace
cargo test --locked --workspace
python -I -B tests/test_setup.py
.\target\release\Sonatina.exe
```

See the [build and CLI guide](docs/setup.md#build), [architecture and dependencies](docs/architecture.md#components) and [contribution guide](CONTRIBUTING.md). For an [issue report](https://github.com/Limburgite/Sonatina-Public/issues), include the version, a minimal reproduction, driver type, sample rate and buffer size. Remove personal identifiers, paths and library contents before posting. Use synthetic material where possible.

Sonatina’s original desktop code is distributed under [Apache-2.0](LICENSE). See [NOTICE](NOTICE), third-party licenses and the [ACE Music agreement](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE) for separate terms. Check permissions for every recording, lyric and model you distribute.

<a name="languages"></a>

## 多语言快速入门 · Quick starts in nine languages

[简体中文](#install) · [繁體中文](#zh-hant) · [English](#english) · [日本語](#ja) · [한국어](#ko) · [Deutsch](#de) · [Español](#es) · [Français](#fr) · [Português do Brasil](#pt-br)

**简体中文**　初次使用可先读[中文入门指南](docs/languages/zh-Hans.md)。已经开始录歌，可以直接查看[耳返与原唱提示](#monitor)、[实时修音参数](#live-tuning)或[多轨剪辑](#mix)。准备开始写歌，请先对照[作词、作曲与参考旋律的组件表](#compose)。

**English**　Start with the [recording and songwriting guide](#english). For setup, model files and troubleshooting, see the [installation guide](docs/setup.md).

<a name="zh-hant"></a>

### 繁體中文 · 電腦卡拉 OK、即時修音與多軌錄音

Sonatina 是一套 Windows 開源歌唱練習與人聲製作軟體。你可以跟著導唱練習，對照音高曲線找出走音的位置，再把滿意的錄音帶到多軌編輯器，調整人聲、和聲與伴奏的平衡。

**先聽清楚自己的聲音。** 接上有線耳機，選好麥克風，在「控制台 → 混音」降低耳返音量後再開啟「耳返」。分別調整伴奏和「原唱導唱」。關掉導唱仍可看著參考旋律練習。若聽見兩層人聲，請檢查音訊介面的直接監聽是否同時開啟。

**錄一遍，再修一個音。** 在「即時修音」選「自然校正」，先唱長音，再試有滑音的樂句。強度決定音高中心要靠近目標多少，自然度則影響顫音和細節。錄完後可獨聽原始人聲，拆分音符、調整時值，或只降低某次換氣的音量。匯入 LRC 或 SRT 後，記得檢查間奏結束後的第一句。

**用自己的歌詞作曲。** 便攜版內附 Flash 安裝工具。首次作曲需連網下載模型及執行環境。選「有歌詞」，關閉「AI 作詞」，每行輸入一句，再選「按詞作曲」。純音樂與自填歌詞都可使用 ACE Music v1 Flash。自動作詞、歌詞辨識與人聲分離各有獨立的選用元件。

[繁體中文安裝與使用指南](docs/languages/zh-Hant.md) · [下載 Windows x64 版](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip)

<a name="ja"></a>

### 日本語 · カラオケ練習、リアルタイム音程補正、ボーカル編集

Sonatina は Windows で歌の練習から録音、ピッチ編集、ミックスまで行えるオープンソースの音楽制作ソフトです。ガイドボーカルを聴きながら難しいフレーズを繰り返し、録音した歌声とお手本の音程を画面上で比較できます。

**ヘッドホンで自分の声を確認する。** 有線ヘッドホンを接続し、マイクを選びます。「ミキサー → ミックス」で音量を下げてから「モニター」をオンにし、伴奏とガイドボーカルの音量を別々に調整します。声が二重に聞こえる場合は、オーディオインターフェースのダイレクトモニターも有効になっていないか確認してください。

**歌いながら補正し、録音後に仕上げる。** 「リアルタイム音程補正」で「ナチュラル」を選び、まず音をまっすぐ伸ばし、次にビブラートをかけてみてください。原曲に合わせて練習する場合は「原曲ボーカル追従」も使えます。補正前の歌声は録音に残るため、あとから音符を分割したり、特定の音の高さや長さだけを調整したりできます。

**自分で書いた歌詞に曲を付ける。** 初回は同梱の `Setup-Flash.cmd` でモデルをダウンロードします。「作曲 → 歌詞あり」で「AI 作詞」をオフにし、フレーズごとに改行して「歌詞から作曲」を選びます。インスト曲と手入力した歌詞には ACE Music v1 Flash を使います。自動作詞、歌詞の文字起こし、音源分離にはそれぞれ追加のツールが必要です。

[日本語のセットアップと操作ガイド](docs/languages/ja.md) · [Windows x64 版をダウンロード](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip)

<a name="ko"></a>

### 한국어 · 노래 연습, 실시간 음정 보정 및 멀티트랙 녹음

Sonatina는 Windows에서 노래방처럼 반주에 맞춰 노래를 연습하고, 녹음한 보컬을 음표 단위로 편집할 수 있는 오픈 소스 프로그램입니다. 부르기 어려운 구간을 반복해서 연습한 뒤 원곡의 멜로디와 자신의 음정이 어디에서 달라지는지 확인할 수 있습니다.

**헤드폰으로 내 목소리 듣기.** 유선 헤드폰을 연결하고 마이크를 선택합니다. ‘콘솔 → 믹스’에서 음량을 낮춘 뒤 ‘모니터’를 켜고 반주와 가이드 보컬의 크기를 각각 조절합니다. 목소리가 두 겹으로 들리면 오디오 인터페이스의 직접 모니터링 기능이 함께 켜져 있는지 확인하세요.

**노래하면서 보정하고 녹음 후에 다듬기.** ‘실시간 음정 보정’에서 ‘자연스럽게’를 선택하고 한 음을 길게 낸 다음 비브라토를 넣어 보세요. 원곡의 선율을 따라 연습할 때는 ‘원곡 보컬 추적’을 사용할 수 있습니다. 녹음에는 보정 전 목소리가 남습니다. 특정 음만 나누어 높이와 길이를 수정하거나, 파형에서 숨소리가 큰 부분만 선택해 음량을 줄일 수 있습니다.

**직접 쓴 가사로 작곡하기.** 처음에는 `Setup-Flash.cmd`를 실행해 모델을 내려받습니다. ‘작곡 → 가사 있음’에서 ‘AI 작사’를 끄고 한 줄에 한 구절씩 입력한 후 ‘가사로 작곡’을 선택합니다. 연주곡이나 직접 입력한 가사에는 ACE Music v1 Flash를 사용합니다. 자동 작사, 가사 인식, 보컬 분리에는 별도의 도구가 필요합니다.

[한국어 설치 및 사용 안내](docs/languages/ko.md) · [Windows x64용 다운로드](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip)

<a name="de"></a>

### Deutsch · Gesang üben, die Tonhöhe korrigieren und mehrere Spuren mischen

Sonatina ist eine quelloffene Windows-Anwendung für Karaoke, Gesangsaufnahmen und Musikproduktion. Üben Sie eine schwierige Zeile in einer Schleife, vergleichen Sie den Verlauf Ihrer Stimme mit der Referenzmelodie und bearbeiten Sie anschließend einzelne Töne in der Aufnahme.

**Die eigene Stimme hören.** Schließen Sie einen kabelgebundenen Kopfhörer an. Wählen Sie das Mikrofon aus, stellen Sie unter **Konsole → Mix** die Lautstärke niedrig ein und schalten Sie **Monitor** ein. Begleitung und Leitgesang lassen sich getrennt regeln. Hören Sie die Stimme doppelt, prüfen Sie, ob gleichzeitig das direkte Monitoring am Audiointerface aktiv ist.

**Die Korrektur beurteilen.** Wählen Sie unter **Live-Tonkorrektur** zunächst **Natürlich**. Halten Sie einen Ton und fügen Sie dann Vibrato hinzu. Vergleichen Sie die korrigierte Stimme mit der unveränderten Aufnahme. Im Editor können Sie Töne teilen, den Einsatz verschieben oder einen einzelnen Atemzug leiser machen. Prüfen Sie Übergänge auch im Zusammenspiel mit den übrigen Spuren.

**Einen eigenen Text vertonen.** Laden Sie beim ersten Mal mit `Setup-Flash.cmd` das Modell und die Laufzeitumgebung herunter. Wählen Sie **Komposition → Mit Text**, deaktivieren Sie **KI-Text**, geben Sie pro Zeile eine Phrase ein und wählen Sie **Vertonen**. ACE Music v1 Flash verarbeitet auch Instrumentalstücke. Für automatische Liedtexte, Transkription und die Trennung von Gesang und Begleitung sind eigene Zusatzkomponenten erforderlich.

[Deutsche Anleitung](docs/languages/de.md) · [Für Windows x64 herunterladen](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip)

<a name="es"></a>

### Español · Karaoke, afinación vocal en tiempo real y mezcla multipista

Sonatina es una aplicación de código abierto para practicar canto, grabar la voz y producir música en Windows. Puedes repetir una frase difícil, comparar tu afinación con la melodía de referencia y editar una sola nota sin volver a grabar la canción entera.

**Escucha tu voz mientras cantas.** Conecta unos auriculares con cable y selecciona el micrófono. En **Consola → Mezcla**, baja el volumen antes de activar **Monitor**. Ajusta por separado el acompañamiento y la voz guía. Si oyes tu voz dos veces, comprueba si también está activa la monitorización directa de la interfaz de audio.

**Ajusta la afinación.** En **Afinación en vivo**, prueba el modo **Natural** con una nota sostenida y después añade vibrato. Para ensayar la melodía original puedes elegir **Seguir voz guía**. La toma sin corregir queda disponible para comparar. En el editor puedes dividir una nota, cambiar su duración o bajar el volumen de una respiración. Escucha el resultado con el resto de las pistas antes de exportar.

**Pon música a tu letra.** La primera vez, ejecuta `Setup-Flash.cmd` para descargar el modelo y sus dependencias. Elige **Componer → Con letra**, desactiva **Letra con IA**, escribe una frase por línea y pulsa **Musicalizar**. ACE Music v1 Flash también genera piezas instrumentales. La escritura automática de letras, la transcripción del canto y la separación de voces requieren componentes adicionales independientes.

[Guía en español](docs/languages/es.md) · [Descargar para Windows x64](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip)

<a name="fr"></a>

### Français · Karaoké, correction de justesse en direct et mixage multipiste

Sonatina est un logiciel libre pour Windows qui permet de travailler le chant, d’enregistrer sa voix et de composer de la musique en local. Répétez une phrase en boucle, comparez votre courbe de hauteur à la mélodie de référence, puis retouchez une note sans reprendre toute la chanson.

**Régler le retour casque.** Branchez un casque filaire et sélectionnez le microphone. Dans **Console → Mixage**, baissez le volume avant d’activer **Retour**. Réglez séparément l’accompagnement et la voix guide. Si vous entendez votre voix en double, vérifiez si l’écoute directe de l’interface audio est également activée.

**Écouter la correction.** Dans **Correction en direct**, choisissez **Naturel**. Tenez une note, puis ajoutez du vibrato. Pour répéter la mélodie d’origine, essayez **Suivre la voix**. La prise sans correction reste disponible pour la comparaison. Dans l’éditeur, vous pouvez scinder une note, décaler son attaque ou atténuer une respiration. Vérifiez ensuite les raccords avec toutes les pistes.

**Mettre vos paroles en musique.** Au premier lancement, utilisez `Setup-Flash.cmd` pour télécharger le modèle et ses dépendances. Dans **Composer → Avec paroles**, désactivez **Paroles IA**, saisissez une phrase par ligne et choisissez **Mettre en musique**. ACE Music v1 Flash permet aussi de composer un morceau instrumental. La rédaction automatique de paroles, la transcription et la séparation des sources nécessitent chacune des composants supplémentaires.

[Guide en français](docs/languages/fr.md) · [Télécharger pour Windows x64](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip)

<a name="pt-br"></a>

### Português do Brasil · Karaokê, afinação em tempo real e mixagem multipista

O Sonatina é um aplicativo de código aberto para praticar canto, gravar a voz e produzir música no Windows. Você pode repetir um trecho difícil, comparar sua afinação com a melodia de referência e editar uma nota sem precisar gravar a música inteira de novo.

**Ajuste o retorno nos fones.** Conecte fones com fio e selecione o microfone. Em **Console → Mixagem**, abaixe o volume antes de ativar **Retorno**. Ajuste o acompanhamento e a voz guia separadamente. Se ouvir a própria voz em dobro, confira se o monitoramento direto da interface de áudio também está ligado.

**Ouça a correção enquanto canta.** Em **Afinação ao vivo**, escolha **Natural**. Sustente uma nota e depois acrescente vibrato. Para ensaiar a melodia original, experimente **Seguir voz guia**. A gravação sem correção continua disponível para comparação. No editor, você pode dividir uma nota, ajustar a entrada de uma frase ou reduzir o volume de uma respiração. Ouça a transição com todas as pistas antes de exportar.

**Crie uma música com sua letra.** Na primeira vez, execute `Setup-Flash.cmd` para baixar o modelo e as dependências. Escolha **Compor → Com letra**, desative **Letra com IA**, escreva uma frase por linha e selecione **Musicar**. O ACE Music v1 Flash também gera faixas instrumentais. A criação automática de letras, a transcrição do canto e a separação de voz e acompanhamento exigem componentes adicionais próprios.

[Guia em português do Brasil](docs/languages/pt-BR.md) · [Baixar para Windows x64](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip)

---

[回到安装说明](#install) · [English](#english) · [Languages](#languages) · [GitHub Releases](https://github.com/Limburgite/Sonatina-Public/releases) · [Contributing](CONTRIBUTING.md)

**致谢 · Credits**　Sonatina contributors, with assistance from Claude, ChatGPT and Gemini.
