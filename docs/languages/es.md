# Sonatina Desktop · Práctica vocal, grabación y mezcla

[English](../../README.md#english) · [简体中文](zh-Hans.md) · [繁體中文](zh-Hant.md) · [日本語](ja.md) · [한국어](ko.md) · [Deutsch](de.md) · **Español** · [Français](fr.md) · [Português (Brasil)](pt-BR.md)

[**Descargar para Windows x64**](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip) · [SHA-256](https://github.com/Limburgite/Sonatina-Public/releases/tag/v0.1.4) · [ACE Music](https://acemusic.ai)

Sonatina reúne la práctica de canto, la edición de afinación y la mezcla multipista en un proyecto de Windows. Permite escuchar la voz guía mientras se graba, repetir una frase difícil y comparar la toma original con la corregida. También se puede poner música a una letra propia o generar un tema instrumental en el equipo.

![Vista multipista con automatización de ganancia e inspector de canal](../images/arrange.png)

## Instalación

Extraiga todo el ZIP en una carpeta NTFS con permisos de escritura y una ruta corta. Abra **Sonatina.exe** para grabar y editar. El formato predeterminado es WAV de 24 bits a 48 kHz. Utilice auriculares con cable y seleccione la entrada física del micrófono para evitar que se cuele el acompañamiento.

Para componer, cierre la aplicación y ejecute **Setup-Flash.cmd**. Lea las [condiciones del modelo](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE). Si las acepta, escriba `YES` y pulse Intro para usar la configuración sugerida. Reserve 22 GB para los 8,59 GB de archivos del modelo y el entorno de ejecución. Si se interrumpe la descarga, vuelva a abrir el instalador. Una vez instalado, puede componer sin conexión.

## Flujo de trabajo

1. **Canto** — Importe la voz y el acompañamiento junto con la letra sincronizada en LRC o SRT. Ajuste la tonalidad y el tempo. Repita una frase en bucle y observe la afinación y las entradas. La voz guía se envía al sistema de escucha.
2. **Afinación** — Use la melodía de referencia o divida y combine notas. Ajuste las transiciones, la deriva tonal y la duración. Compare consonantes y vibrato con la toma sin procesar.
3. **Mezcla** — Desplace, recorte o divida fragmentos. Ajuste la ganancia, el panorama, los envíos, las inserciones y la automatización. Compruebe que la exportación conserve la cola de reverberación.
4. **Composición** — Describa el estilo y los instrumentos. Elija un tema instrumental o desactive la escritura automática e introduzca una frase por línea. Use `[verse]` y `[chorus]` para marcar secciones y compare varias versiones.

![Composición a partir de una letra propia](../images/compose.png)

## Tecnología y límites

El motor en Rust separa la grabación del retorno de auriculares. La corrección en vivo funde dos señales retardadas. La edición posterior superpone segmentos sincronizados con el período de la voz. Flash genera unidades musicales que un modelo de difusión y un decodificador convierten en estéreo a 48 kHz. La escritura de letras requiere Gemma 4 E4B, la transcripción Qwen3-ASR 1.7B y la separación HTDemucs con ONNX Runtime. FFmpeg añade otros formatos de exportación. Estos componentes se instalan por separado.

Se superaron 966 pruebas y se omitieron 47 de forma predeterminada. Se ejecutaron aparte con éxito nueve pruebas del motor y nueve del instalador. El retorno independiente simulado con períodos de 3 ms registró una media de 7,76 ms. En una frase aguda sintética con ruido, reverberación y filtración del acompañamiento, persistieron falsas detecciones en el 25,5 % de las tramas silenciosas. Una GPU de prueba generó 60 segundos de música en unos 56 segundos. El rendimiento depende del equipo.

[Instalación y compilación](../setup.md) · [Arquitectura](../architecture.md) · [Mediciones](../validation.md) · [Limitaciones](../limitations.md)

[Apache-2.0](../../LICENSE) · [NOTICE](../../NOTICE) · [Claude / ChatGPT / Gemini](../../CONTRIBUTING.md)
