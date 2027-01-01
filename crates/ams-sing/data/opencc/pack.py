"""Pack the OpenCC dictionaries into `hanzi.bin`, which `src/hanzi.rs` reads.

    python -I -X utf8 crates/ams-sing/data/opencc/pack.py <folder with the OpenCC .txt files>

The folder holds data/dictionary/*.txt of OpenCC 1.1.9 (Apache-2.0, see
LICENSE beside this file). What is changed from the originals is listed in
README.md; what is added for lyrics stands in house.txt beside this file.
The result is raw DEFLATE of UTF-8 text with these sections:

  #st-char    a Simplified character and its Traditional forms, usual first
  #st-phrase  a phrase, and (after a tab) its Traditional form when that is
              not what the characters give one by one
  #ts-char    a Traditional character, its Simplified form, and `=` when
              the character is also ordinary in Simplified text
  #ts-phrase  as #st-phrase, the other way
  #tw #hk     OpenCC's standard form and the form used there
  #strong     words that a phrase before them may not cut into
  #near       a key, the form it takes, and (each after a tab) what must
              stand before it, after it or in the same clause
  #yue-char #yue-phrase  the same for Cantonese lines

Phrases are sorted by code point and as long as their translation.
With `--try` nothing is written: lines from the standard input are shown
as they are cut into phrases and converted (OpenCC's standard forms).
"""
import itertools
import re
import sys
import zlib
from pathlib import Path

# The app writes 台 in every interface text, as most of Taiwan does (and 濕);
# Hong Kong readers know the plain forms of these better (啟德, 搵).
HOUSE_TW = {"臺": "台", "溼": "濕", "葱": "蔥"}
HOUSE_HK = {"羣": "群", "牀": "床", "峯": "峰", "麪": "麵", "啓": "啟", "搵": "搵"}
# 著 is read zhù here and stays; elsewhere it is 着 in Simplified. OpenCC's
# reverse list has 著名, 著作 and others, but not these.
ZHU = ["原著", "專著", "編著", "論著", "譯著", "土著", "遺著", "拙著", "著有", "卓著"]


def read(folder, name):
    table = {}
    for line in (folder / (name + ".txt")).read_text("utf-8").splitlines():
        if line and not line.startswith("#"):
            key, values = line.split("\t")
            table[key] = values.split(" ")
    return table


def expand(text):
    """{a|b}c is ac and bc."""
    parts = re.split(r"\{([^{}]*)\}", text)
    return ["".join(p) for p in itertools.product(*(p.split("|") if i % 2 else [p] for i, p in enumerate(parts)))]


def house():
    """house.txt: the lines of each section."""
    sections, name = {}, None
    for line in Path(__file__).with_name("house.txt").read_text("utf-8").splitlines():
        if line.startswith("["):
            name = line.strip("[]")
        elif line.strip() and not line.startswith("#"):
            sections.setdefault(name, []).append(line)
    return sections


class House:
    """The app's own words, in the forms OpenCC works with."""

    def __init__(self, st_char, back, tw):
        self.st, self.back, self.tw = st_char, back, tw
        self.text = house()

    def items(self, section):
        for line in self.text.get(section, []):
            yield from line.split()

    def key(self, word):
        return "".join(self.back.get(c, c) for c in word)

    def standard(self, word):
        """Taiwan's 裡 is 裏 in OpenCC's lists, and 著 is 着."""
        def one(c):
            if c == "著":
                return "着"
            forms = self.st.get(self.back.get(c, c), [])
            return c if c in forms else next((f for f in forms if self.tw.get(f) == c), c)
        return "".join(map(one, word))

    def full(self, key, form, usual):
        """`form` for all of `key`: one character stands for the change of
        that character only, the others are as `usual`."""
        form = key if form == "." else self.standard(form)
        if len(form) < len(key):
            form = "".join(form if self.back.get(form, form) == c else usual(c) for c in key)
        # 鍊 is 炼 on its own and 链 in 项链; 鈕 is 钮, but 纽 in 纽扣; 藉 stays
        # in 慰藉, but is 借 in 借口.
        assert key in (self.key(form), self.key(form.replace("鍊", "鏈").replace("鈕", "紐").replace("藉", "借"))), (key, form)
        return form

    def words(self, section):
        found = {}
        for item in self.items(section):
            left, _, right = item.partition("=")
            for word in expand(left):
                value = self.standard(word)
                if right:
                    value = self.full(self.key(word), right, dict(zip(self.key(word), value)).get)
                assert len(value) == len(word), item
                for key in {self.key(word), self.key(word).replace("覆", "复")}:
                    if found.get(key, value) != value:
                        print("two forms:", key, found[key], value)
                    found[key] = value
        return found

    def rules(self, section, usual):
        """key, form, before, after, near; the form in full."""
        for line in self.text.get(section, []):
            keys, *conditions = re.split(r" ([<>~]) ", line)
            where = dict(zip(conditions[::2], conditions[1::2]))
            keys, _, form = keys.strip().partition("=")
            for key in expand(keys):
                assert key == self.key(key), key
                yield key, self.full(key, form, usual), [where.get(sign, "").strip() for sign in "<>~"]


CLAUSE = re.compile(r"\w{0,24}$"), re.compile(r"\w{0,24}")


class Converter:
    """What hanzi.rs does with the lists for one line, for checking them."""

    def __init__(self, usual, entries, strong, near):
        self.usual, self.entries, self.strong = usual, entries, strong
        self.longest = max(map(len, entries))
        self.near = {}
        for key, value, where in near:
            self.near.setdefault(key, []).append((value, [w.split() for w in where]))

    def match(self, text, at, end, table):
        return next((text[at:to] for to in range(min(end, at + self.longest), at, -1) if text[at:to] in table), None)

    def convert(self, text, without=None, show=False):
        out, at = [], 0
        kept = self.entries.pop(without, None)
        while at < len(text):
            key = self.match(text, at, len(text), self.entries) or text[at]
            for cut in range(at + 1, at + len(key)):
                word = self.match(text, cut, len(text), self.strong)
                if word and cut + len(word) > at + len(key):
                    key = self.match(text, at, cut, self.entries) or text[at]
                    break
            to = at + len(key)
            value = self.entries.get(key) or self.usual(key)
            for form, (before, after, around) in self.near.get(key, []):
                clause = CLAUSE[0].search(text[:at])[0], CLAUSE[1].match(text[to:])[0]
                if ((not before or text[:at].endswith(tuple(before))) and (not after or text[to:].startswith(tuple(after)))
                        and (not around or any(w in part for w in around for part in clause))):
                    value = form
                    break
            out.append(value)
            at = to
        if kept is not None:
            self.entries[without] = kept
        return "|".join(out) if show else "".join(out)


def main():
    folder = Path(sys.argv[1])
    st_char, st_phrase, ts_char, ts_phrase, tw, hk, tw_rev, hk_rev = (read(folder, n) for n in (
        "STCharacters", "STPhrases", "TSCharacters", "TSPhrases", "TWVariants", "HKVariants",
        "TWVariantsRevPhrases", "HKVariantsRevPhrases"))

    # Straight from Taiwan's and Hong Kong's forms to Simplified: a form
    # OpenCC first turns into its standard one goes where that one goes.
    back = {c: v[0] for c, v in ts_char.items()}
    back["擡"] = "抬"
    for table in (tw, hk):
        for standard, forms in table.items():
            for form in forms:
                if form not in back and form not in st_char and form != back.get(standard, standard):
                    back[form] = back.get(standard, standard)

    def simplified(text):
        return "".join(back.get(c, c) for c in text)

    # A form nobody has a font for says less than the original (嗰).
    back = {k: v for k, v in back.items() if ord(v) < 0x10000}
    ours = House(st_char, back, {k: v[0] for k, v in tw.items()} | HOUSE_TW)
    back.update(item.split("=") for item in ours.items("simplified") if len(item) == 3)
    for item in ours.items("alone"):
        c, usual_form = item.split("=")
        st_char[c] = [usual_form] + [f for f in st_char[c] if f != usual_form]
    for c in ours.items("both"):
        st_char[c].append(c)

    phrases = {k: v[0] for k, v in ts_phrase.items()}
    for word in ZHU + [k for table in (tw_rev, hk_rev) for k in table if "著" in k]:
        phrases.setdefault(word, "".join(c if c == "著" else simplified(c) for c in word))
    for word in ours.items("simplified drop"):
        phrases.pop(word, None)
    phrases.update(item.split("=") for item in ours.items("simplified") if len(item) > 3)
    # 藉着 is 藉著 in Taiwan.
    phrases |= {k.replace("着", "著"): v for k, v in phrases.items() if "着" in k}

    # Characters of the Traditional list that Simplified text has too (乾坤,
    # 慰藉, 瞭望): seeing one does not make a text Traditional.
    shared = {c for c, v in ts_char.items() if c in v} | {"著"}

    def usual(text):
        return "".join(st_char.get(c, [c])[0] for c in text)

    entries = {k: v[0] for k, v in st_phrase.items()}
    for item in ours.items("forms"):
        old, new = map(ours.standard, item.split("="))
        entries = {k: v.replace(old, new) for k, v in entries.items()}
    for word in ours.items("drop"):
        if not entries.pop(word, None):
            print("not in the list:", word)
    words, strong = ours.words("words"), ours.words("strong")
    entries.update(words)
    entries.update(strong)
    near = list(ours.rules("near", usual))
    for key, _, _ in near:
        if len(key) > 1:
            entries.setdefault(key, usual(key))
    check = Converter(usual, entries, strong, near)
    # Many of our words come from {…|…}. One that changes nothing is left out,
    # the shorter ones first as the longer lean on them; but not if what
    # follows could reach into it (without 奋斗 there is 斗的).
    keyed = {key for key, _, _ in near}
    starts = {key[:n] for key in entries for n in range(1, len(key))}
    for word in sorted(words.keys() - strong.keys() - keyed - st_phrase.keys(), key=lambda w: (len(w), w)):
        got = check.convert(word, without=word, show=True)
        if got.replace("|", "") != words[word]:
            continue
        at, safe = 0, True
        for part in got.split("|"):
            safe &= word[at:at + len(part)] not in keyed and (at == 0 or word[at:] not in starts)
            at += len(part)
        if safe:
            del entries[word]
    for word, form in (words | strong).items():
        if check.convert(word) != form:
            print("not kept:", word, form, check.convert(word))
    if "--try" in sys.argv:
        for line in sys.stdin.read().splitlines():
            print(line, check.convert(line, show=True))
        return
    yue = {c: form for c, form in (item.split("=") for item in ours.items("cantonese alone"))}
    yue_words = ours.words("cantonese words")

    out = ["#st-char"]
    out += [k + "".join(v) for k, v in sorted(st_char.items())]
    out.append("#st-phrase")
    for k, v in sorted(entries.items()):
        assert len(k) == len(v), k
        out.append(k if v == usual(k) else k + "\t" + v)
    out.append("#ts-char")
    out += [k + v + ("=" if k in shared else "") for k, v in sorted(back.items())]
    out.append("#ts-phrase")
    for k, v in sorted(phrases.items()):
        assert len(k) == len(v), k
        out.append(k if v == simplified(k) else k + "\t" + v)
    for name, table, house in (("#tw", tw, HOUSE_TW), ("#hk", hk, HOUSE_HK)):
        out.append(name)
        forms = {k: v[0] for k, v in table.items() if v[0] != k}
        forms.update(house)
        out += [k + v for k, v in sorted(forms.items())]
    out.append("#strong")
    out += sorted(strong)
    out.append("#near")
    out += ["\t".join([key, value, *where]) for key, value, where in near]
    out.append("#yue-char")
    out += [k + v for k, v in sorted(yue.items())]
    out.append("#yue-phrase")
    out += [k + "\t" + v for k, v in sorted(yue_words.items())]
    text = ("\n".join(out) + "\n").encode("utf-8")
    packer = zlib.compressobj(9, zlib.DEFLATED, -15)
    packed = packer.compress(text) + packer.flush()
    Path(__file__).with_name("hanzi.bin").write_bytes(packed)
    print(len(text), "bytes of text,", len(packed), "packed;", len(st_char), "+", len(entries), "to Traditional,",
          len(back), "+", len(phrases), "to Simplified")
    if "--show" in sys.argv:
        print("shared", "".join(sorted(shared)))
        print("added", {k: v for k, v in back.items() if k not in ts_char})


if __name__ == "__main__":
    main()
