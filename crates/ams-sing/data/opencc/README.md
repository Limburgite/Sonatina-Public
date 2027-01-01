# OpenCC dictionaries

Simplified and Traditional Chinese word and character lists of
[OpenCC](https://github.com/BYVoid/OpenCC) 1.1.9, by Carbo Kuo (BYVoid)
and contributors, licensed under the Apache License 2.0 (`LICENSE`).

`hanzi.bin` is made from `data/dictionary/{STPhrases, STCharacters, TSPhrases,
TSCharacters, TWVariants, HKVariants, TWVariantsRevPhrases,
HKVariantsRevPhrases}.txt` by `pack.py`. Changed from the originals:

- of several translations of a phrase only the first is kept;
- a phrase whose characters give the right answer one by one is stored
  without its translation;
- the forms of Taiwan and Hong Kong go straight to Simplified, and the
  phrases in which 著 stays 著 in Simplified are completed (`ZHU`);
- Taiwan's 臺 溼 葱 are written 台 濕 蔥, and Hong Kong's 羣 牀 峯 麪 啓 揾 are
  written 群 床 峰 麵 啟 搵 (`HOUSE_TW`, `HOUSE_HK`);
- characters whose Simplified form has no glyph in any usual font (嗰 → 𠮶)
  stay as they are;
- `house.txt` adds what lyrics need: words, family names, the forms Taiwan
  uses, phrases that are taken out because they join the end of one word
  with the start of the next (影后 in 电影后来), rules for characters that
  depend on what stands around them (眼泪都干了 is 乾, 你都干了什么 is 幹), and
  the words of Cantonese. Its first lines say how it is written.

After a change of `house.txt` run

    python -I -X utf8 pack.py <folder of the OpenCC lists>

It names words that are given in two forms and words that do not come out
as they are written; with `--try` it shows how lines of the standard input
are cut and converted. Then run `cargo test -p ams-sing`: `tests/chinese.rs`
has 1,386 lyric lines and 806 phrases with their answers.
