# Sonatina Desktop · Répétition, enregistrement et production vocale

[English](../../README.md#english) · [简体中文](zh-Hans.md) · [繁體中文](zh-Hant.md) · [日本語](ja.md) · [한국어](ko.md) · [Deutsch](de.md) · [Español](es.md) · **Français** · [Português (Brasil)](pt-BR.md)

[**Télécharger pour Windows x64**](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip) · [SHA-256](https://github.com/Limburgite/Sonatina-Public/releases/tag/v0.1.4) · [ACE Music](https://acemusic.ai)

Sonatina réunit le travail de la voix, la correction de hauteur et le mixage multipiste dans un même projet Windows. Vous pouvez écouter la voix témoin au casque, reprendre une seule phrase, puis comparer la prise brute et sa version corrigée. La composition locale permet de mettre vos paroles en musique ou de créer un morceau instrumental.

![Pistes de voix, accompagnement et chœurs avec automatisation du gain](../images/arrange.png)

## Installation

Extrayez toute l’archive ZIP dans un dossier NTFS accessible en écriture, avec un chemin court. Lancez **Sonatina.exe** pour enregistrer et monter. Le format d’export par défaut est WAV, 24 bits à 48 kHz. Pour limiter la reprise de l’accompagnement par le micro, utilisez un casque filaire.

Pour composer, fermez le logiciel et lancez **Setup-Flash.cmd**. Lisez les [conditions du modèle](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE). Si vous les acceptez, saisissez `YES` puis validez la configuration proposée avec Entrée. Prévoyez 22 Go libres pour le modèle de 8,59 Go et son environnement. Relancez le programme d’installation pour reprendre un téléchargement interrompu. La composition fonctionne ensuite hors ligne.

## De la répétition au mixage

- **Chant** — Importez la voix, l’accompagnement et les paroles horodatées en LRC ou SRT. Ajustez la tonalité et le tempo. Travaillez une phrase en boucle et vérifiez la justesse ainsi que les départs. La voix témoin passe par le circuit d’écoute.
- **Correction** — Suivez la mélodie de référence ou scindez et réunissez des notes. Ajustez leur durée, les glissés et la dérive de hauteur. Comparez les consonnes et le vibrato avec la prise brute.
- **Montage** — Déplacez ou découpez les régions. Réglez le gain, le panoramique, les départs d’effets, les inserts et l’automatisation par piste. Vérifiez la fin de la réverbération à l’export.
- **Composition** — Décrivez le style et les instruments. Choisissez un instrumental ou désactivez la rédaction automatique et saisissez une phrase par ligne. Les balises `[verse]` et `[chorus]` structurent le texte. Écoutez plusieurs versions avant d’en conserver une.

![Composition avec paroles saisies à la main](../images/compose.png)

## Traitement et limites

Le moteur Rust sépare l’enregistrement du retour casque. En direct, la correction combine deux signaux retardés par fondu croisé. Après la prise, elle superpose des fragments synchronisés sur la période de la voix. Flash produit des jetons musicaux, puis un modèle de diffusion et un décodeur restituent un signal stéréo à 48 kHz. La rédaction des paroles requiert Gemma 4 E4B, la transcription Qwen3-ASR 1.7B et la séparation HTDemucs avec ONNX Runtime. FFmpeg ajoute des formats d’export. Ces éléments sont à installer séparément.

966 tests réussis, 47 écartés par défaut. Neuf tests du moteur parmi ces derniers et neuf tests du programme d’installation ont aussi réussi. Le retour vocal séparé a atteint 7,76 ms en moyenne en simulation, pour des périodes de 3 ms. Sur une phrase aiguë synthétique mêlée à du bruit, de la réverbération et de l’accompagnement, 25,5 % des trames silencieuses présentaient encore une fausse détection après traitement. Un essai sur GPU a produit 60 secondes de musique en environ 56 secondes. Ces valeurs dépendent de la configuration.

[Installation et compilation](../setup.md) · [Architecture](../architecture.md) · [Mesures](../validation.md) · [Limites](../limitations.md)

[Apache-2.0](../../LICENSE) · [NOTICE](../../NOTICE) · [Claude / ChatGPT / Gemini](../../CONTRIBUTING.md)
