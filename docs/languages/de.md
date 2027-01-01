# Sonatina Desktop · Gesang üben, aufnehmen und mischen

[English](../../README.md#english) · [简体中文](zh-Hans.md) · [繁體中文](zh-Hant.md) · [日本語](ja.md) · [한국어](ko.md) · **Deutsch** · [Español](es.md) · [Français](fr.md) · [Português (Brasil)](pt-BR.md)

[**Windows x64 herunterladen**](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip) · [SHA-256](https://github.com/Limburgite/Sonatina-Public/releases/tag/v0.1.4) · [ACE Music](https://acemusic.ai)

Sonatina verbindet Gesangsübungen, Aufnahme, Tonhöhenkorrektur und Mehrspurproduktion in einem Windows-Projekt. Sie können beim Einsingen die Leitstimme hören, einzelne Zeilen neu aufnehmen und die bearbeitete Stimme mit dem Original vergleichen. Aus eigenen Texten oder einer Beschreibung entsteht auf Wunsch ein lokaler Songentwurf.

![Mehrspuransicht mit Pegelautomation und Kanalzug](../images/arrange.png)

## Einrichtung

Entpacken Sie das gesamte ZIP-Archiv in einen beschreibbaren NTFS-Ordner mit kurzem Pfad. **Sonatina.exe** startet den Editor. Die Voreinstellung für den Export ist WAV mit 24 Bit und 48 kHz. Verwenden Sie für die Aufnahme möglichst kabelgebundene Kopfhörer und einen echten Mikrofoneingang.

Zum Komponieren schließen Sie das Programm und starten **Setup-Flash.cmd**. Lesen Sie die [Modellbedingungen](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE). Geben Sie bei Zustimmung `YES` ein und bestätigen Sie die vorgeschlagene Konfiguration mit der Eingabetaste. Das Programm lädt 8,59 GB Modelldateien sowie die Laufzeitumgebung herunter. Halten Sie 22 GB frei. Ein erneuter Start setzt den Download fort. Nach der Installation funktioniert die Komposition offline.

## Vom ersten Durchgang zur Mischung

1. **Singen** — Importieren Sie Begleitung, Gesang und zeitcodierte Texte im LRC- oder SRT-Format. Passen Sie Tonart und Tempo an, wiederholen Sie einen Abschnitt und kontrollieren Sie Tonhöhe und Einsatz. Die Leitstimme liegt auf dem Monitorweg. Lautsprecher können ins Mikrofon übersprechen.
2. **Korrigieren** — Nutzen Sie die Referenzmelodie oder teilen und verbinden Sie einzelne Noten. Bearbeiten Sie Übergänge, Tonhöhenverlauf und Dauer. Vergleichen Sie Konsonanten und Vibrato mit der unbearbeiteten Spur.
3. **Mischen** — Verschieben und schneiden Sie Clips. Bearbeiten Sie Pegel, Panorama, Effektwege, Inserts und Automation pro Kanal. Prüfen Sie beim Export, ob der Nachhall vollständig ausklingt.
4. **Komponieren** — Wählen Sie ein Instrumentalstück oder deaktivieren Sie die automatische Texterstellung und geben Sie eine Phrase pro Zeile ein. `[verse]` und `[chorus]` markieren Abschnitte. Mehrere Entwürfe lassen sich direkt vergleichen.

![Komposition mit eigenem Text und WAV-Ausgabe](../images/compose.png)

## Technik und Messwerte

Die Rust-Engine trennt Aufnahme und Abhörsignal. Die Live-Korrektur überblendet zwei verzögerte Signale. Nach der Aufnahme arbeitet die Korrektur mit tonhöhensynchroner Überlagerung. Flash erzeugt Musik-Token und wandelt sie über ein Diffusionsmodell und einen Decoder in Stereo mit 48 kHz um. Für Liedtexte, Transkription und Quellentrennung benötigen Sie separat Gemma 4 E4B, Qwen3-ASR 1.7B beziehungsweise HTDemucs mit ONNX Runtime. Weitere Codecs erfordern FFmpeg.

966 Tests bestanden, 47 wurden standardmäßig übersprungen. Hinzu kommen neun bestandene Engine-Prüfungen aus dieser Teilmenge und neun Installertests. Im simulierten getrennten Monitorweg ergaben sich bei 3 ms Periodendauer im Mittel 7,76 ms. Bei hohen Tönen mit Raumhall, Rauschen und Übersprechen enthielten trotz Bereinigung 25,5 % der stummen Analysefenster einen falschen Tonhöhenbefund. Auf einem GPU-Testsystem dauerte die Generierung eines 60-Sekunden-Stücks rund 56 Sekunden. Die Laufzeit hängt von Hardware und Auslastung ab.

[Installation und Build](../setup.md) · [Signalfluss](../architecture.md) · [Messdaten](../validation.md) · [Einschränkungen](../limitations.md)

[Apache-2.0](../../LICENSE) · [NOTICE](../../NOTICE) · [Claude / ChatGPT / Gemini](../../CONTRIBUTING.md)
