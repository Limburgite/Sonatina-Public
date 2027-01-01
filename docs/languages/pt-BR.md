# Sonatina Desktop · Prática de canto, gravação e mixagem

[English](../../README.md#english) · [简体中文](zh-Hans.md) · [繁體中文](zh-Hant.md) · [日本語](ja.md) · [한국어](ko.md) · [Deutsch](de.md) · [Español](es.md) · [Français](fr.md) · **Português (Brasil)**

[**Baixar para Windows x64**](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip) · [SHA-256](https://github.com/Limburgite/Sonatina-Public/releases/tag/v0.1.4) · [ACE Music](https://acemusic.ai)

O Sonatina reúne prática de canto, edição de afinação e mixagem multipista em um projeto no Windows. Você pode ouvir a voz de referência enquanto grava, refazer apenas um trecho e comparar a tomada original com a versão corrigida. Também pode musicar uma letra própria ou criar uma faixa instrumental no computador.

![Arranjo com automação de ganho e controles de canal](../images/arrange.png)

## Instalação

Extraia todo o ZIP em uma pasta NTFS com caminho curto e permissão de gravação. Abra **Sonatina.exe** para gravar e editar. A exportação padrão usa WAV de 24 bits a 48 kHz. Para reduzir o vazamento do acompanhamento, use fones com fio e selecione a entrada física do microfone.

Para compor, feche o aplicativo e execute **Setup-Flash.cmd**. Leia os [termos do modelo](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE). Se concordar, digite `YES` e pressione Enter para usar a configuração sugerida. Reserve 22 GB de espaço para os 8,59 GB de arquivos do modelo e o ambiente de execução. Se o download parar, abra o instalador novamente. Após a instalação, é possível compor sem conexão.

## Da gravação à faixa final

- **Canto** — Importe a voz e o acompanhamento com a letra sincronizada em LRC ou SRT. Ajuste a tonalidade e o andamento. Repita uma frase e observe a afinação e as entradas. A voz de referência segue para o retorno dos fones.
- **Afinação** — Use a melodia original como referência ou divida e una notas. Edite a duração, a variação de altura e as transições. Confira as consoantes e o vibrato na gravação original.
- **Mixagem** — Mova, corte e divida clipes. Ajuste ganho, panorama, envios, efeitos de inserção e automação por canal. Verifique se a exportação conserva o final da reverberação.
- **Composição** — Descreva o estilo e os instrumentos. Escolha uma faixa instrumental ou desative a letra automática e digite uma frase por linha. Use `[verse]` e `[chorus]` para separar as seções. Ouça as versões antes de salvar.

![Tela de composição com letra manual e exportação WAV](../images/compose.png)

## Processamento e limites

O mecanismo de áudio em Rust separa a gravação do retorno. A correção ao vivo combina dois sinais com atrasos variáveis. A edição posterior sobrepõe trechos sincronizados com o período da voz. O Flash gera unidades musicais que passam por um modelo de difusão e um decodificador até formar o áudio estéreo a 48 kHz. A escrita de letras usa Gemma 4 E4B, a transcrição usa Qwen3-ASR 1.7B e a separação usa HTDemucs com ONNX Runtime. O FFmpeg acrescenta outros formatos. Esses componentes exigem instalação separada.

Os testes padrão tiveram 966 aprovações e 47 casos ignorados. Nove testes adicionais do mecanismo e nove do instalador também passaram. A simulação do retorno separado com períodos de 3 ms apresentou média de 7,76 ms. Em uma frase aguda sintética com ruído, reverberação e vazamento do acompanhamento, 25,5% dos quadros silenciosos ainda registraram uma detecção indevida após o processamento. Em uma GPU de teste, gerar 60 segundos de música levou cerca de 56 segundos. O tempo varia conforme o equipamento.

[Instalação e compilação](../setup.md) · [Arquitetura](../architecture.md) · [Medições](../validation.md) · [Limitações](../limitations.md)

[Apache-2.0](../../LICENSE) · [NOTICE](../../NOTICE) · [Claude / ChatGPT / Gemini](../../CONTRIBUTING.md)
