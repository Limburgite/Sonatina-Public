# Sonatina Desktop · 노래 연습부터 녹음, 음정 편집, 작곡까지

[English](../../README.md#english) · [简体中文](zh-Hans.md) · [繁體中文](zh-Hant.md) · [日本語](ja.md) · **한국어** · [Deutsch](de.md) · [Español](es.md) · [Français](fr.md) · [Português (Brasil)](pt-BR.md)

[**Windows x64 버전 다운로드**](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip) · [SHA-256](https://github.com/Limburgite/Sonatina-Public/releases/tag/v0.1.4) · [ACE Music](https://acemusic.ai)

Sonatina는 노래 연습과 보컬 제작을 하나의 프로젝트에서 진행하는 Windows 앱입니다. 원곡 보컬을 들으며 노래하고, 어려운 구절만 다시 녹음한 뒤 원본과 보정한 음성을 비교할 수 있습니다. 직접 작성한 가사로 곡을 만들거나 가사 없이 연주곡을 생성할 수도 있습니다.

![멀티트랙 타임라인과 게인 자동화 편집](../images/arrange.png)

## 설치 및 실행

쓰기 권한이 있는 짧은 NTFS 경로에 ZIP 파일을 모두 풀고 **Sonatina.exe**를 실행합니다. 기본 내보내기 형식은 24비트 48 kHz WAV입니다. 모니터링에는 유선 헤드폰과 실제 마이크를 권장합니다.

작곡을 사용하려면 앱을 닫고 **Setup-Flash.cmd**를 실행합니다. [모델 약관](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE)에 동의하면 `YES`를 입력하고 Enter 키로 권장 구성을 선택합니다. 첫 설치에는 약 8.59 GB의 모델 파일과 실행 환경이 필요합니다. 여유 공간을 22 GB 이상 확보하세요. 중단되면 같은 파일을 다시 실행해 이어받을 수 있습니다. 설치 후에는 오프라인으로 작곡합니다.

## 사용 방법

- **노래 연습**　보컬과 반주를 불러오고 LRC 또는 SRT 가사를 맞춥니다. 조성과 속도를 조절하고 구절을 반복하면서 기준 음과 실제 음정을 비교합니다. 스피커로 재생하면 반주가 마이크에 들어갈 수 있습니다.
- **음정 보정**　기준 선율에 맞춰 자동 보정하거나 음표를 분할·병합하고 음정 변화와 길이를 조정합니다. 자음과 비브라토가 자연스러운지 원본과 비교합니다.
- **믹싱**　클립을 이동하거나 나누고 트랙별 게인, 팬, 센드, 인서트와 자동화를 조절합니다. 잔향이 끝까지 포함되는지 내보낸 파일을 확인합니다.
- **작곡**　악기와 분위기를 지정합니다. 연주곡을 선택하거나 AI 작사를 끄고 한 줄에 한 구절씩 입력합니다. `[verse]`와 `[chorus]`로 구분하고 여러 버전을 비교합니다.

![수동 가사 입력과 작곡 설정](../images/compose.png)

## 처리 방식과 한계

Rust 엔진이 녹음과 모니터링 신호를 분리합니다. 실시간 보정은 두 지연 신호를 교차 페이드하고, 녹음 후에는 음정 주기에 맞추어 파형을 겹쳐 합성합니다. Flash는 음악 토큰을 생성한 다음 확산 모델과 디코더를 통해 48 kHz 스테레오로 변환합니다. 자동 작사는 Gemma 4 E4B, 가사 인식은 Qwen3-ASR 1.7B, 음원 분리는 HTDemucs와 ONNX Runtime, 추가 코덱은 FFmpeg를 별도로 설치해야 합니다.

일반 테스트 966개를 통과했고 47개는 기본 실행에서 제외했습니다. 별도로 실행한 엔진 테스트 9개와 설치 도구 테스트 9개도 통과했습니다. 독립 보컬 경로의 3 ms 주기 시뮬레이션에서 평균 지연은 7.76 ms였습니다. 고음에 잔향과 소음, 반주 유입이 겹치면 처리 후에도 무음 프레임의 25.5%에서 음정을 잘못 감지했습니다. 한 GPU 환경에서 60초 곡의 생성 단계에 약 56초가 걸렸습니다. 실제 장치와 부하에 따라 달라집니다.

[설치와 빌드](../setup.md) · [처리 구조](../architecture.md) · [시험 결과](../validation.md) · [제약 사항](../limitations.md)

[Apache-2.0](../../LICENSE) · [NOTICE](../../NOTICE) · [Claude / ChatGPT / Gemini](../../CONTRIBUTING.md)
