(() => {
  const intl = {};

  // UAX #29 character classification helpers for Intl.Segmenter.
  const isSpace = (code) =>
    code === 0x20 ||
    (code >= 0x09 && code <= 0x0d) ||
    code === 0x85 ||
    code === 0xa0 ||
    code === 0x1680 ||
    (code >= 0x2000 && code <= 0x200a) ||
    code === 0x2028 ||
    code === 0x2029 ||
    code === 0x202f ||
    code === 0x205f ||
    code === 0x3000;

  const isGraphemeControl = (code) =>
    (code <= 0x1f && code !== 0x0a && code !== 0x0d) ||
    (code >= 0x7f && code <= 0x9f) ||
    code === 0xad ||
    code === 0x061c ||
    code === 0x180e ||
    code === 0x200b ||
    code === 0x200e ||
    code === 0x200f ||
    code === 0x2028 ||
    code === 0x2029 ||
    (code >= 0x202a && code <= 0x202e) ||
    (code >= 0x2060 && code <= 0x206f) ||
    code === 0xfeff ||
    (code >= 0xfff9 && code <= 0xfffb) ||
    (code >= 0x1bca0 && code <= 0x1bca3) ||
    (code >= 0x1d173 && code <= 0x1d17a) ||
    (code >= 0xe0000 && code <= 0xe001f) ||
    (code >= 0xe0080 && code <= 0xe0fff);

  const isGraphemePrepend = (code) =>
    (code >= 0x0600 && code <= 0x0605) ||
    code === 0x06dd ||
    code === 0x070f ||
    code === 0x0890 ||
    code === 0x0891 ||
    code === 0x08e2 ||
    code === 0x110bd ||
    code === 0x110cd;

  const isGraphemeExtend = (code) =>
    (code >= 0x0300 && code <= 0x036f) ||
    (code >= 0x0483 && code <= 0x0489) ||
    (code >= 0x0591 && code <= 0x05bd) ||
    code === 0x05bf ||
    code === 0x05c1 ||
    code === 0x05c2 ||
    code === 0x05c4 ||
    code === 0x05c5 ||
    code === 0x05c7 ||
    (code >= 0x0610 && code <= 0x061a) ||
    (code >= 0x064b && code <= 0x065f) ||
    code === 0x0670 ||
    (code >= 0x06d6 && code <= 0x06dc) ||
    (code >= 0x06df && code <= 0x06e4) ||
    (code >= 0x06e7 && code <= 0x06e8) ||
    (code >= 0x06ea && code <= 0x06ed) ||
    (code >= 0x0900 && code <= 0x0902) ||
    code === 0x093a ||
    code === 0x093c ||
    (code >= 0x0941 && code <= 0x0948) ||
    code === 0x094d ||
    (code >= 0x0951 && code <= 0x0957) ||
    code === 0x0962 ||
    code === 0x0963 ||
    code === 0x0981 ||
    code === 0x09bc ||
    (code >= 0x09c1 && code <= 0x09c4) ||
    code === 0x09cd ||
    code === 0x09e2 ||
    code === 0x09e3 ||
    code === 0x0a3c ||
    (code >= 0x0a41 && code <= 0x0a4d) ||
    code === 0x0abc ||
    (code >= 0x0ac1 && code <= 0x0ac8) ||
    code === 0x0acd ||
    code === 0x0b3c ||
    code === 0x0b4d ||
    code === 0x0bcd ||
    code === 0x0c4d ||
    code === 0x0ccd ||
    code === 0x0d4d ||
    code === 0x0e31 ||
    (code >= 0x0e34 && code <= 0x0e3a) ||
    (code >= 0x0e47 && code <= 0x0e4e) ||
    (code >= 0x1ab0 && code <= 0x1aff) ||
    (code >= 0x1dc0 && code <= 0x1dff) ||
    code === 0x200c ||
    (code >= 0x20d0 && code <= 0x20ff) ||
    code === 0x302a ||
    code === 0x302b ||
    code === 0x302c ||
    code === 0x302d ||
    code === 0x3099 ||
    code === 0x309a ||
    (code >= 0xfe00 && code <= 0xfe0f) ||
    (code >= 0xfe20 && code <= 0xfe2f) ||
    code === 0xff9e ||
    code === 0xff9f ||
    (code >= 0x1f3fb && code <= 0x1f3ff) ||
    (code >= 0xe0020 && code <= 0xe007f) ||
    (code >= 0xe0100 && code <= 0xe01ef);

  const isGraphemeSpacingMark = (code) =>
    code === 0x0903 ||
    code === 0x093b ||
    (code >= 0x093e && code <= 0x0940) ||
    (code >= 0x0949 && code <= 0x094c) ||
    code === 0x094e ||
    code === 0x094f ||
    code === 0x0982 ||
    code === 0x0983 ||
    (code >= 0x09be && code <= 0x09c0) ||
    code === 0x09c7 ||
    code === 0x09c8 ||
    code === 0x09cb ||
    code === 0x09cc ||
    code === 0x09d7 ||
    (code >= 0x0abe && code <= 0x0ac0) ||
    code === 0x0ac9 ||
    code === 0x0acb ||
    code === 0x0acc ||
    code === 0x0e33 ||
    code === 0x0eb3;

  const isRegionalIndicator = (code) => code >= 0x1f1e6 && code <= 0x1f1ff;

  const isExtendedPictographic = (code) =>
    code === 0x00a9 ||
    code === 0x00ae ||
    code === 0x203c ||
    code === 0x2049 ||
    code === 0x2122 ||
    code === 0x2139 ||
    (code >= 0x2194 && code <= 0x2199) ||
    code === 0x21a9 ||
    code === 0x21aa ||
    code === 0x231a ||
    code === 0x231b ||
    code === 0x2328 ||
    code === 0x23cf ||
    (code >= 0x23e9 && code <= 0x23f3) ||
    (code >= 0x23f8 && code <= 0x23fa) ||
    code === 0x24c2 ||
    code === 0x25aa ||
    code === 0x25ab ||
    code === 0x25b6 ||
    code === 0x25c0 ||
    (code >= 0x25fb && code <= 0x25fe) ||
    (code >= 0x2600 && code <= 0x27bf) ||
    code === 0x2934 ||
    code === 0x2935 ||
    (code >= 0x2b05 && code <= 0x2b07) ||
    code === 0x2b1b ||
    code === 0x2b1c ||
    code === 0x2b50 ||
    code === 0x2b55 ||
    code === 0x3030 ||
    code === 0x303d ||
    code === 0x3297 ||
    code === 0x3299 ||
    (code >= 0x1f000 && code <= 0x1f0ff) ||
    (code >= 0x1f170 && code <= 0x1f19a) ||
    (code >= 0x1f200 && code <= 0x1f2ff) ||
    (code >= 0x1f300 && code <= 0x1f3fa) ||
    (code >= 0x1f400 && code <= 0x1faff);

  const isIndicLinker = (code) =>
    code === 0x094d ||
    code === 0x09cd ||
    code === 0x0acd ||
    code === 0x0b4d ||
    code === 0x0c4d ||
    code === 0x0d4d;

  const isIndicConsonant = (code) =>
    (code >= 0x0915 && code <= 0x0939) ||
    (code >= 0x0958 && code <= 0x095f) ||
    (code >= 0x0995 && code <= 0x09b9) ||
    (code >= 0x0a95 && code <= 0x0ab9) ||
    (code >= 0x0b15 && code <= 0x0b39) ||
    (code >= 0x0c15 && code <= 0x0c39) ||
    (code >= 0x0d15 && code <= 0x0d3a);

  // Grapheme cluster break classes (UAX #29).
  const GB_OTHER = 0;
  const GB_CR = 1;
  const GB_LF = 2;
  const GB_CONTROL = 3;
  const GB_EXTEND = 4;
  const GB_ZWJ = 5;
  const GB_RI = 6;
  const GB_PREPEND = 7;
  const GB_SPACING_MARK = 8;
  const GB_L = 9;
  const GB_V = 10;
  const GB_T = 11;
  const GB_LV = 12;
  const GB_LVT = 13;

  const graphemeClass = (code) => {
    if (code === 0x0d) return GB_CR;
    if (code === 0x0a) return GB_LF;
    if (code === 0x200d) return GB_ZWJ;
    if (isGraphemeControl(code)) return GB_CONTROL;
    if (isGraphemeExtend(code)) return GB_EXTEND;
    if (isRegionalIndicator(code)) return GB_RI;
    if (isGraphemePrepend(code)) return GB_PREPEND;
    if (isGraphemeSpacingMark(code)) return GB_SPACING_MARK;
    if ((code >= 0x1100 && code <= 0x115f) || (code >= 0xa960 && code <= 0xa97c)) return GB_L;
    if ((code >= 0x1160 && code <= 0x11a7) || (code >= 0xd7b0 && code <= 0xd7c6)) return GB_V;
    if ((code >= 0x11a8 && code <= 0x11ff) || (code >= 0xd7cb && code <= 0xd7fb)) return GB_T;
    if (code >= 0xac00 && code <= 0xd7a3) {
      return (code - 0xac00) % 28 === 0 ? GB_LV : GB_LVT;
    }
    return GB_OTHER;
  };

  // Returns sorted UTF-16 code unit boundary offsets: [0, b1, ..., text.length].
  const computeGraphemeBoundaries = (text) => {
    const len = text.length;
    if (len === 0) return [0];
    let ascii = true;
    for (let index = 0; index < len; index += 1) {
      if (text.charCodeAt(index) > 0x7f) {
        ascii = false;
        break;
      }
    }
    if (ascii) {
      const bounds = [0];
      for (let index = 0; index < len; index += 1) {
        if (text.charCodeAt(index) === 0x0d && index + 1 < len &&
            text.charCodeAt(index + 1) === 0x0a) {
          index += 1;
        }
        bounds.push(index + 1);
      }
      return bounds;
    }

    const bounds = [0];
    let prevCls = -1;
    let riCount = 0;
    // extPictState: 0 = none, 1 = ExtPict Extend*, 2 = ExtPict Extend* ZWJ
    let extPictState = 0;
    // indicState: 0 = none, 1 = Consonant [Extend]*, 2 = Consonant ... Linker [Extend]*
    let indicState = 0;

    for (let index = 0; index < len; ) {
      const code = text.codePointAt(index);
      const step = code > 0xffff ? 2 : 1;
      const cls = graphemeClass(code);
      const extPict = isExtendedPictographic(code);
      const indicCons = isIndicConsonant(code);
      const indicLink = isIndicLinker(code);

      if (index > 0) {
        let shouldBreak = true;
        if (prevCls === GB_CR && cls === GB_LF) {
          shouldBreak = false; // GB3
        } else if (prevCls === GB_CONTROL || prevCls === GB_CR || prevCls === GB_LF) {
          shouldBreak = true; // GB4
        } else if (cls === GB_CONTROL || cls === GB_CR || cls === GB_LF) {
          shouldBreak = true; // GB5
        } else if (prevCls === GB_L &&
            (cls === GB_L || cls === GB_V || cls === GB_LV || cls === GB_LVT)) {
          shouldBreak = false; // GB6
        } else if ((prevCls === GB_LV || prevCls === GB_V) && (cls === GB_V || cls === GB_T)) {
          shouldBreak = false; // GB7
        } else if ((prevCls === GB_LVT || prevCls === GB_T) && cls === GB_T) {
          shouldBreak = false; // GB8
        } else if (cls === GB_EXTEND || cls === GB_ZWJ) {
          shouldBreak = false; // GB9
        } else if (cls === GB_SPACING_MARK) {
          shouldBreak = false; // GB9a
        } else if (prevCls === GB_PREPEND) {
          shouldBreak = false; // GB9b
        } else if (indicState === 2 && indicCons) {
          shouldBreak = false; // GB9c
        } else if (extPictState === 2 && extPict) {
          shouldBreak = false; // GB11
        } else if (prevCls === GB_RI && cls === GB_RI && (riCount & 1) === 1) {
          shouldBreak = false; // GB12/13
        }
        if (shouldBreak) bounds.push(index);
      }

      if (cls === GB_RI) {
        riCount = prevCls === GB_RI ? riCount + 1 : 1;
      } else {
        riCount = 0;
      }

      if (extPict) {
        extPictState = 1;
      } else if (cls === GB_EXTEND && extPictState === 1) {
        extPictState = 1;
      } else if (cls === GB_ZWJ && extPictState === 1) {
        extPictState = 2;
      } else {
        extPictState = 0;
      }

      if (indicCons) {
        indicState = 1;
      } else if (indicLink && (indicState === 1 || indicState === 2)) {
        indicState = 2;
      } else if ((cls === GB_EXTEND || cls === GB_ZWJ) && indicState > 0) {
        // Keep current indicState across Extend/ZWJ.
      } else {
        indicState = 0;
      }

      prevCls = cls;
      index += step;
    }
    bounds.push(len);
    return bounds;
  };

  // Word segmentation helpers (UAX #29 inspired).
  const isWordDigit = (code) => code >= 0x30 && code <= 0x39;
  const isWordLetter = (code) =>
    (code >= 0x41 && code <= 0x5a) ||
    (code >= 0x61 && code <= 0x7a) ||
    (code >= 0xc0 && code <= 0x024f && code !== 0xd7 && code !== 0xf7) ||
    (code >= 0x0370 && code <= 0x052f) ||
    (code >= 0x0590 && code <= 0x06ff) ||
    (code >= 0x0900 && code <= 0x0dff) ||
    (code >= 0xac00 && code <= 0xd7a3);
  const isHiragana = (code) => (code >= 0x3041 && code <= 0x3096) || code === 0x30fc;
  const isKatakana = (code) => (code >= 0x30a1 && code <= 0x30fa) || code === 0x30fc;
  const isHan = (code) =>
    (code >= 0x4e00 && code <= 0x9fff) ||
    (code >= 0x3400 && code <= 0x4dbf) ||
    (code >= 0x20000 && code <= 0x2a6df);

  // Word token classes: 1=space, 2=letter, 3=digit, 4=underscore, 5=hiragana, 6=katakana, 7=han, 8=other
  const wordTokenKind = (code) => {
    if (isSpace(code)) return 1;
    if (isWordLetter(code)) return 2;
    if (isWordDigit(code)) return 3;
    if (code === 0x5f) return 4;
    if (isHiragana(code)) return 5;
    if (isKatakana(code)) return 6;
    if (isHan(code)) return 7;
    return 8;
  };

  // Advances `start` past one full UAX #29 grapheme cluster in `cps`.
  const advanceGraphemeCluster = (cps, start) => {
    const n = cps.length;
    let prevCls = graphemeClass(cps[start]);
    let riCount = prevCls === GB_RI ? 1 : 0;
    let extPictState = isExtendedPictographic(cps[start]) ? 1 : 0;
    let indicState = isIndicConsonant(cps[start]) ? 1 : 0;
    let i = start + 1;

    while (i < n) {
      const code = cps[i];
      const cls = graphemeClass(code);
      const extPict = isExtendedPictographic(code);
      const indicCons = isIndicConsonant(code);
      const indicLink = isIndicLinker(code);

      let shouldBreak = true;
      if (prevCls === GB_CR && cls === GB_LF) {
        shouldBreak = false; // GB3
      } else if (prevCls === GB_CONTROL || prevCls === GB_CR || prevCls === GB_LF) {
        shouldBreak = true; // GB4
      } else if (cls === GB_CONTROL || cls === GB_CR || cls === GB_LF) {
        shouldBreak = true; // GB5
      } else if (prevCls === GB_L &&
          (cls === GB_L || cls === GB_V || cls === GB_LV || cls === GB_LVT)) {
        shouldBreak = false; // GB6
      } else if ((prevCls === GB_LV || prevCls === GB_V) && (cls === GB_V || cls === GB_T)) {
        shouldBreak = false; // GB7
      } else if ((prevCls === GB_LVT || prevCls === GB_T) && cls === GB_T) {
        shouldBreak = false; // GB8
      } else if (cls === GB_EXTEND || cls === GB_ZWJ) {
        shouldBreak = false; // GB9
      } else if (cls === GB_SPACING_MARK) {
        shouldBreak = false; // GB9a
      } else if (prevCls === GB_PREPEND) {
        shouldBreak = false; // GB9b
      } else if (indicState === 2 && indicCons) {
        shouldBreak = false; // GB9c
      } else if (extPictState === 2 && extPict) {
        shouldBreak = false; // GB11
      } else if (prevCls === GB_RI && cls === GB_RI && (riCount & 1) === 1) {
        shouldBreak = false; // GB12/13
      }
      if (shouldBreak) break;

      riCount = cls === GB_RI ? (prevCls === GB_RI ? riCount + 1 : 1) : 0;
      if (extPict) extPictState = 1;
      else if (cls === GB_EXTEND && extPictState === 1) extPictState = 1;
      else if (cls === GB_ZWJ && extPictState === 1) extPictState = 2;
      else extPictState = 0;

      if (indicCons) indicState = 1;
      else if (indicLink && (indicState === 1 || indicState === 2)) indicState = 2;
      else if (!((cls === GB_EXTEND || cls === GB_ZWJ) && indicState > 0)) indicState = 0;

      prevCls = cls;
      i += 1;
    }
    return i;
  };

  const computeWordSegments = (text) => {
    const len = text.length;
    const bounds = [0];
    const wordLike = [];
    if (len === 0) return { bounds, wordLike };

    // Collect code points and offsets so lookahead for WB6/WB7/WB11/WB12 is O(1).
    const cps = [];
    const offs = [];
    for (let i = 0; i < len; ) {
      const cp = text.codePointAt(i);
      cps.push(cp);
      offs.push(i);
      i += cp > 0xffff ? 2 : 1;
    }
    const n = cps.length;

    let i = 0;
    while (i < n) {
      const cp = cps[i];
      const k = wordTokenKind(cp);
      if (k === 1) {
        // Group consecutive whitespace (keeping \r\n together, splitting newlines if distinct).
        if (cp === 0x0d && i + 1 < n && cps[i + 1] === 0x0a) {
          i += 2;
        } else if (cp === 0x0a || cp === 0x0d) {
          i += 1;
        } else {
          i += 1;
          while (i < n && wordTokenKind(cps[i]) === 1 && cps[i] !== 0x0a && cps[i] !== 0x0d) {
            i += 1;
          }
        }
        bounds.push(i < n ? offs[i] : len);
        wordLike.push(false);
      } else if (k === 2 || k === 3 || k === 4) {
        let lastKind = k;
        i += 1;
        while (i < n) {
          const nextCp = cps[i];
          if (isGraphemeExtend(nextCp) || nextCp === 0x200d) {
            i += 1;
            continue;
          }
          const nk = wordTokenKind(nextCp);
          if (nk === 2 || nk === 3 || nk === 4) {
            lastKind = nk;
            i += 1;
            continue;
          }
          // WB6/WB7: apostrophe / right single quote inside word (It's, l’année).
          if ((nextCp === 0x27 || nextCp === 0x2019) && lastKind === 2 &&
              i + 1 < n && wordTokenKind(cps[i + 1]) === 2) {
            i += 2;
            lastKind = 2;
            continue;
          }
          // WB11/WB12: decimal/group separator inside number (42.5, 1,000).
          if ((nextCp === 0x2e || nextCp === 0x2c) && lastKind === 3 &&
              i + 1 < n && wordTokenKind(cps[i + 1]) === 3) {
            i += 2;
            lastKind = 3;
            continue;
          }
          break;
        }
        bounds.push(i < n ? offs[i] : len);
        wordLike.push(true);
      } else if (k === 5 || k === 6 || k === 7) {
        i += 1;
        while (i < n && (wordTokenKind(cps[i]) === k || isGraphemeExtend(cps[i]))) {
          i += 1;
        }
        bounds.push(i < n ? offs[i] : len);
        wordLike.push(true);
      } else {
        // Single grapheme punctuation / symbol / emoji token (WB3c/WB15/WB16).
        i = advanceGraphemeCluster(cps, i);
        bounds.push(i < n ? offs[i] : len);
        wordLike.push(false);
      }
    }
    return { bounds, wordLike };
  };

  // Sentence segmentation helpers (UAX #29 SB3–SB11).
  const isSentenceSep = (code) =>
    code === 0x0a || code === 0x0d || code === 0x85 || code === 0x2028 || code === 0x2029;
  const isSentenceATerm = (code) =>
    code === 0x2e || code === 0x2024 || code === 0xfe52 || code === 0xff0e;
  const isSentenceSTerm = (code) =>
    code === 0x21 ||
    code === 0x3f ||
    code === 0x0589 ||
    code === 0x061f ||
    code === 0x06d4 ||
    code === 0x0964 ||
    code === 0x0965 ||
    code === 0x203c ||
    code === 0x203d ||
    code === 0x2047 ||
    code === 0x2048 ||
    code === 0x2049 ||
    code === 0x3002 ||
    code === 0xff01 ||
    code === 0xff1f ||
    code === 0xff61;
  const isSentenceClose = (code) =>
    code === 0x22 ||
    code === 0x27 ||
    code === 0x28 ||
    code === 0x29 ||
    code === 0x5b ||
    code === 0x5d ||
    code === 0x7b ||
    code === 0x7d ||
    code === 0xab ||
    code === 0xbb ||
    code === 0x2018 ||
    code === 0x2019 ||
    code === 0x201c ||
    code === 0x201d ||
    code === 0x3009 ||
    code === 0x300b ||
    code === 0x300d ||
    code === 0x300f ||
    code === 0x3011 ||
    code === 0xff09;
  const isSentenceSp = (code) => isSpace(code) && !isSentenceSep(code);
  const isLowerLetter = (code) =>
    (code >= 0x61 && code <= 0x7a) ||
    (code >= 0xdf && code <= 0xf6) ||
    (code >= 0xf8 && code <= 0xff);

  const computeSentenceBoundaries = (text) => {
    const len = text.length;
    if (len === 0) return [0];
    const cps = [];
    const offs = [];
    for (let i = 0; i < len; ) {
      const cp = text.codePointAt(i);
      cps.push(cp);
      offs.push(i);
      i += cp > 0xffff ? 2 : 1;
    }
    const n = cps.length;
    const bounds = [0];
    let i = 0;

    while (i < n) {
      const cp = cps[i];
      if (isSentenceSep(cp)) {
        if (cp === 0x0d && i + 1 < n && cps[i + 1] === 0x0a) i += 2;
        else i += 1;
        if (i < n) bounds.push(offs[i]);
        continue;
      }

      if (isSentenceATerm(cp) || isSentenceSTerm(cp)) {
        let sawSTerm = isSentenceSTerm(cp);
        let j = i + 1;
        // Consume consecutive terminators (e.g. "...", "?!").
        while (j < n && (isSentenceATerm(cps[j]) || isSentenceSTerm(cps[j]))) {
          if (isSentenceSTerm(cps[j])) sawSTerm = true;
          j += 1;
        }
        const termEnd = j;
        // Check SB6/SB7 on pure ATerm (`.`): no break before digit or letter without space
        // (e.g. "3.50", "example.com", "p.m.").
        if (!sawSTerm && termEnd < n) {
          const next = cps[termEnd];
          if (isWordDigit(next) || isWordLetter(next)) {
            i = termEnd;
            continue;
          }
        }
        // Consume Close* then Sp* then optional Sep.
        while (j < n && isSentenceClose(cps[j])) j += 1;
        const afterClose = j;
        while (j < n && isSentenceSp(cps[j])) j += 1;
        const afterSp = j;

        // SB8: for pure ATerm (`.`), do not break if followed by lowercase letter
        // (e.g. "e.g. apples", "i.e. foo", "U.S.A. is").
        if (!sawSTerm && afterSp < n && isLowerLetter(cps[afterSp])) {
          i = afterClose;
          continue;
        }

        // Consume trailing Sep (SB9/SB10/SB11: newline stays attached to ending sentence).
        if (j < n && isSentenceSep(cps[j])) {
          if (cps[j] === 0x0d && j + 1 < n && cps[j + 1] === 0x0a) j += 2;
          else j += 1;
        }
        i = j;
        if (i < n) bounds.push(offs[i]);
        continue;
      }

      i += 1;
    }

    if (bounds[bounds.length - 1] !== len) bounds.push(len);
    return bounds;
  };

  const makeSegmentEntry = (text, bounds, wordLike, segIndex) => {
    const start = bounds[segIndex];
    const end = bounds[segIndex + 1];
    const entry = {
      segment: text.slice(start, end),
      index: start,
      input: text,
    };
    if (wordLike !== null) entry.isWordLike = wordLike[segIndex];
    return entry;
  };

  const SEGMENTS_DATA = new WeakMap();

  const SegmentsPrototype = {
    containing(codeUnitIndex) {
      const data = SEGMENTS_DATA.get(this);
      if (data === undefined) {
        throw new TypeError(
          "Method %Segments.prototype%.containing called on incompatible receiver",
        );
      }
      const text = data.text;
      let index = +codeUnitIndex;
      if (Number.isNaN(index) || index === 0) index = 0;
      else if (!Number.isFinite(index)) return undefined;
      else index = Math.trunc(index);
      if (index < 0 || index >= text.length) return undefined;
      const bounds = data.bounds;
      let lo = 0;
      let hi = bounds.length - 2;
      while (lo <= hi) {
        const mid = (lo + hi) >> 1;
        if (index < bounds[mid]) {
          hi = mid - 1;
        } else if (index >= bounds[mid + 1]) {
          lo = mid + 1;
        } else {
          return makeSegmentEntry(text, bounds, data.wordLike, mid);
        }
      }
      return undefined;
    },
    [Symbol.iterator]() {
      const data = SEGMENTS_DATA.get(this);
      if (data === undefined) {
        throw new TypeError(
          "Method %Segments.prototype%[@@iterator] called on incompatible receiver",
        );
      }
      const { text, bounds, wordLike } = data;
      const count = bounds.length - 1;
      let cursor = 0;
      return {
        next() {
          if (cursor >= count) return { value: undefined, done: true };
          const value = makeSegmentEntry(text, bounds, wordLike, cursor);
          cursor += 1;
          return { value, done: false };
        },
        [Symbol.iterator]() { return this; },
      };
    },
  };

  class Segmenter {
    #locale;
    #granularity;
    #cache = new Map();
    #cacheCharacters = 0;

    constructor(locales, options) {
      this.#locale = resolveIntlLocale(locales);
      const source = getOptionsObject(options);
      readEnumOption(source, "localeMatcher", ["lookup", "best fit"], "best fit", "Intl.Segmenter");
      this.#granularity = readEnumOption(
        source,
        "granularity",
        ["grapheme", "word", "sentence"],
        "grapheme",
        "Intl.Segmenter",
      );
    }

    get [Symbol.toStringTag]() { return "Intl.Segmenter"; }

    resolvedOptions() {
      return {
        locale: this.#locale,
        granularity: this.#granularity,
      };
    }

    segment(input) {
      const text = toStringValue(input);
      const granularity = this.#granularity;
      let cached = text.length >= 32 ? this.#cache.get(text) : undefined;
      if (cached === undefined) {
        if (granularity === "word") {
          cached = computeWordSegments(text);
        } else if (granularity === "sentence") {
          cached = { bounds: computeSentenceBoundaries(text), wordLike: null };
        } else {
          cached = { bounds: computeGraphemeBoundaries(text), wordLike: null };
        }
        if (text.length >= 32) {
          const limit = 1 << 18;
          while (this.#cache.size > 0 && this.#cacheCharacters + text.length > limit) {
            const oldest = this.#cache.keys().next().value;
            this.#cache.delete(oldest);
            this.#cacheCharacters -= oldest.length;
          }
          this.#cache.set(text, cached);
          this.#cacheCharacters += text.length;
        }
      }
      const segments = Object.create(SegmentsPrototype);
      SEGMENTS_DATA.set(segments, {
        text,
        bounds: cached.bounds,
        wordLike: cached.wordLike,
      });
      return segments;
    }
  }

  // QuickJS-NG ships without the v8x Intl stubs that Node applications rely on.
  // Provide small, deterministic fallbacks only for constructors the engine does
  // not provide; native implementations, when present, stay authoritative.
  const supportedLocalesOf = (locales) =>
    Array.isArray(locales) ? locales : (locales ? [locales] : []);
  const callable = (name, Impl) => {
    function Constructor(...args) {
      return new Impl(...args);
    }
    Object.defineProperty(Constructor, "name", { value: name });
    Constructor.prototype = Impl.prototype;
    Object.defineProperty(Impl.prototype, "constructor", {
      value: Constructor, writable: true, configurable: true,
    });
    return Constructor;
  };
  // Only Collator, DateTimeFormat and NumberFormat may be called without `new`;
  // the other constructors require it, matching ECMA-402/Node.
  const install = (name, Impl, callWithoutNew = false) => {
    const value = callWithoutNew ? callable(name, Impl) : Impl;
    Object.defineProperty(intl, name, {
      value, writable: true, configurable: true,
    });
    if (typeof value.supportedLocalesOf !== "function") {
      Object.defineProperty(value, "supportedLocalesOf", {
        value: supportedLocalesOf, writable: true, configurable: true,
      });
    }
  };

  install("Segmenter", Segmenter);

  const pad2 = (value) => String(value).padStart(2, "0");

  let cldr;
  const getCldr = () => cldr ??= require("node:thinpack/internal/intl_cldr");
  let displayNamesData;
  const getDisplayNamesData = () =>
    displayNamesData ??= require("node:thinpack/internal/intl_display_names");

  const toStringValue = (value) => {
    if (typeof value === "symbol") {
      throw new TypeError("Cannot convert a Symbol value to a string");
    }
    return String(value);
  };

  const intlOps = () => globalThis.__thinpack.core.ops;

  const parseFixedOffset = (text) => {
    const match = /^([+-])(\d{2})(?::?(\d{2}))?$/.exec(text);
    if (match === null) return null;
    const hours = Number(match[2]);
    const minutes = match[3] === undefined ? 0 : Number(match[3]);
    if (hours > 23 || minutes > 59) return null;
    const sign = match[1] === "-" ? -1 : 1;
    const seconds = sign * (hours * 3600 + minutes * 60);
    const id = `${seconds < 0 ? "-" : "+"}${pad2(hours)}:${pad2(minutes)}`;
    return { id, seconds };
  };

  const formatGmtOffset = (seconds, long) => {
    const sign = seconds < 0 ? "-" : "+";
    const total = Math.abs(seconds);
    const hours = Math.floor(total / 3600);
    const minutes = Math.floor((total % 3600) / 60);
    const remainder = total % 60;
    const hourText = long ? pad2(hours) : String(hours);
    const minuteText = pad2(minutes);
    if (remainder !== 0) {
      return `GMT${sign}${hourText}:${minuteText}:${pad2(remainder)}`;
    }
    if (minutes === 0 && !long) return `GMT${sign}${hourText}`;
    return `GMT${sign}${hourText}:${minuteText}`;
  };

  const canonicalizeLocale = (tag) => {
    const parts = String(tag).replace(/_/g, "-").split("-").filter(Boolean);
    if (parts.length === 0) return "en-US";
    const output = [parts[0].toLowerCase()];
    let index = 1;
    if (parts[index] && /^[A-Za-z]{4}$/.test(parts[index])) {
      const script = parts[index].toLowerCase();
      output.push(script[0].toUpperCase() + script.slice(1));
      index += 1;
    }
    if (parts[index] && (/^[A-Za-z]{2}$/.test(parts[index]) || /^\d{3}$/.test(parts[index]))) {
      output.push(parts[index].toUpperCase());
      index += 1;
    }
    for (; index < parts.length; index += 1) output.push(parts[index]);
    return output.join("-");
  };

  const resolveLocale = (locales) => {
    const requested = Array.isArray(locales) ? locales[0] : locales;
    if (requested === undefined || requested === null) return "en-US";
    return canonicalizeLocale(requested);
  };

  const opDefaultZone = (tzEnv, hasProcessEnv) =>
    intlOps().op_intl_default_time_zone(tzEnv, hasProcessEnv);

  const opZoneOffset = (zone, timestampMs) => {
    const packed = intlOps().op_intl_time_zone_offset(zone, timestampMs);
    return {
      offset: packed >> 1,
      dst: (packed & 1) === 1,
    };
  };

  const GMT_DISPLAY_ALIASES = new Set([
    "etc/gmt+0",
    "etc/gmt-0",
    "etc/gmt0",
    "etc/greenwich",
    "greenwich",
  ]);

  const resolveTimeZone = (data, requested) => {
    const text = typeof requested === "string" ? requested : toStringValue(requested);
    const fixed = parseFixedOffset(text);
    if (fixed !== null) return { resolved: fixed.id, zone: fixed.id };
    const lower = text.toLowerCase();
    const canonical = data.aliases[lower];
    if (canonical !== undefined) {
      if (GMT_DISPLAY_ALIASES.has(lower)) return { resolved: canonical, zone: "Etc/GMT" };
      return { resolved: canonical, zone: canonical };
    }
    opZoneOffset(text, 0);
    return { resolved: text, zone: text };
  };

  const resolveDefaultTimeZone = (data) => {
    const environment = globalThis.process?.env;
    const hasProcessEnv = environment !== null && typeof environment === "object";
    const tzEnv = hasProcessEnv && typeof environment.TZ === "string" ? environment.TZ : undefined;
    const raw = opDefaultZone(tzEnv, hasProcessEnv);
    if (raw === "") {
      if (tzEnv !== undefined && tzEnv !== "") {
        const trimmed = tzEnv.startsWith(":") ? tzEnv.slice(1) : tzEnv;
        const looksCanonicalCase = /^[A-Z]/.test(trimmed) &&
          (!trimmed.includes("/") || trimmed !== trimmed.toUpperCase());
        if (looksCanonicalCase) {
          const lower = trimmed.toLowerCase();
          const canonical = data.aliases[lower];
          if (canonical !== undefined) {
            const zone = GMT_DISPLAY_ALIASES.has(lower) ? "Etc/GMT" : canonical;
            try {
              opZoneOffset(zone, 0);
              return { resolved: canonical, zone };
            } catch {
              return { resolved: undefined, zone: "Etc/Unknown" };
            }
          }
        }
      }
      return { resolved: undefined, zone: "Etc/Unknown" };
    }
    if (raw === "Etc/Unknown") return { resolved: "Etc/Unknown", zone: "Etc/Unknown" };
    if (raw === "GMT") return { resolved: "+00:00", zone: "+00:00" };
    const lower = raw.toLowerCase();
    if (lower === "etc/gmt" || GMT_DISPLAY_ALIASES.has(lower)) {
      return { resolved: "UTC", zone: "Etc/GMT" };
    }
    const canonical = data.aliases[lower] ?? raw;
    return { resolved: canonical, zone: canonical };
  };

  const displayTimeZoneName = (data, zone, style, offsetSeconds, dst) => {
    if (style === "shortOffset") return formatGmtOffset(offsetSeconds, false);
    if (style === "longOffset") return formatGmtOffset(offsetSeconds, true);
    if (zone === "+00:00" || zone === "Etc/GMT") {
      if (style === "short" || style === "shortGeneric") return "GMT";
      if (style === "long" || style === "longGeneric") return "Greenwich Mean Time";
      return formatGmtOffset(offsetSeconds, false);
    }
    if (zone === "UTC" && style === "shortGeneric") {
      return formatGmtOffset(offsetSeconds, false);
    }
    const zoneNames = data.zoneNames[zone] ?? {};
    const metazoneId = data.zoneMetazone[zone];
    const metazoneNames = metazoneId === undefined ? undefined : data.metazoneNames[metazoneId];
    // Europe/Dublin uses negative DST in IANA tzdb (isdst=1 for winter GMT,
    // isdst=0 for summer IST), whereas CLDR treats UTC+0 as standard and UTC+1 as daylight.
    const effectiveDst = zone === "Europe/Dublin" ? offsetSeconds !== 0 : dst;
    const kind = effectiveDst ? "daylight" : "standard";
    if (style === "short" || style === "long") {
      const name = zoneNames[style]?.[kind] ?? metazoneNames?.[style]?.[kind];
      if (typeof name === "string") return name;
      return formatGmtOffset(offsetSeconds, style === "long");
    }
    if (style === "shortGeneric") {
      const name = zoneNames.short?.generic ??
        metazoneNames?.short?.generic ??
        metazoneNames?.short?.standard ??
        metazoneNames?.short?.daylight ??
        zoneNames.long?.generic ??
        metazoneNames?.long?.generic;
      if (typeof name === "string") return name;
      return formatGmtOffset(offsetSeconds, false);
    }
    if (style === "longGeneric") {
      const name = zoneNames.long?.generic ?? metazoneNames?.long?.generic;
      if (typeof name === "string") return name;
      return formatGmtOffset(offsetSeconds, true);
    }
    return formatGmtOffset(offsetSeconds, false);
  };

  const civilFromDays = (days) => {
    const shifted = days + 719468;
    const era = Math.floor(shifted / 146097);
    const dayOfEra = shifted - era * 146097;
    const yearOfEra = Math.floor(
      (dayOfEra - Math.floor(dayOfEra / 1460) + Math.floor(dayOfEra / 36524) -
        Math.floor(dayOfEra / 146096)) / 365,
    );
    let year = yearOfEra + era * 400;
    const dayOfYear =
      dayOfEra - (365 * yearOfEra + Math.floor(yearOfEra / 4) - Math.floor(yearOfEra / 100));
    const monthPrime = Math.floor((5 * dayOfYear + 2) / 153);
    const day = dayOfYear - Math.floor((153 * monthPrime + 2) / 5) + 1;
    const month = monthPrime + (monthPrime < 10 ? 3 : -9);
    if (month <= 2) year += 1;
    return { year, month, day };
  };

  const clipEpochMs = (number) => {
    if (!Number.isFinite(number)) throw new RangeError("Invalid time value");
    const clipped = Math.trunc(number);
    if (Math.abs(clipped) > 8_640_000_000_000_000) throw new RangeError("Invalid time value");
    return clipped === 0 ? 0 : clipped;
  };

  const toEpochMs = (value) => {
    if (value === undefined) return Date.now();
    const number = value instanceof Date ? value.getTime() : Number(value);
    return clipEpochMs(number);
  };

  // Follows ECMA-402 PartitionDateTimeRangePattern: reject undefined with TypeError,
  // convert both endpoints with ToNumber before checking finiteness / TimeClip.
  const parseRangeEndpoints = (startDate, endDate) => {
    if (startDate === undefined || endDate === undefined) {
      throw new TypeError("Invalid time value");
    }
    const start = Number(startDate);
    const end = Number(endDate);
    return [clipEpochMs(start), clipEpochMs(end)];
  };

  const DATE_STYLES = {
    short: { month: "numeric", day: "numeric", year: "2-digit" },
    medium: { month: "short", day: "numeric", year: "numeric" },
    long: { month: "long", day: "numeric", year: "numeric" },
    full: { weekday: "long", month: "long", day: "numeric", year: "numeric" },
  };
  const TIME_STYLES = {
    short: { hour: "numeric", minute: "2-digit" },
    medium: { hour: "numeric", minute: "2-digit", second: "2-digit" },
    long: { hour: "numeric", minute: "2-digit", second: "2-digit", timeZoneName: "short" },
    full: { hour: "numeric", minute: "2-digit", second: "2-digit", timeZoneName: "long" },
  };
  const ENUM_VALUES = {
    weekday: ["long", "short", "narrow"],
    era: ["long", "short", "narrow"],
    year: ["numeric", "2-digit"],
    month: ["numeric", "2-digit", "long", "short", "narrow"],
    day: ["numeric", "2-digit"],
    dayPeriod: ["narrow", "short", "long"],
    hour: ["numeric", "2-digit"],
    minute: ["numeric", "2-digit"],
    second: ["numeric", "2-digit"],
    timeZoneName: ["short", "long", "shortOffset", "longOffset", "shortGeneric", "longGeneric"],
    dateStyle: ["full", "long", "medium", "short"],
    timeStyle: ["full", "long", "medium", "short"],
    hourCycle: ["h11", "h12", "h23", "h24"],
  };

  // English CLDR 48.0 day-period rules matching ICU 78.3 / Node.js v26.13.1.
  // "noon" applies at 12:00 exact across the displayed minute/second precision.
  const formatDayPeriod = (style, hour24, minute, second, hasMinute, hasSecond) => {
    if (hour24 < 12) return "in the morning";
    if (hour24 === 12 && (!hasMinute || minute === 0) && (!hasSecond || second === 0)) {
      return style === "narrow" ? "n" : "noon";
    }
    if (hour24 < 18) return "in the afternoon";
    if (hour24 < 21) return "in the evening";
    return "at night";
  };

  // U+2009 THIN SPACE + U+2013 EN DASH + U+2009 THIN SPACE (CLDR en range separator).
  const RANGE_SEPARATOR = "\u2009\u2013\u2009";

  const buildDateTimeSegments = (formatter, epochMs, offsetSeconds, dst) => {
    const data = getCldr();
    const locale = data.locale;
    const options = formatter._formatFields;
    const localMs = epochMs + offsetSeconds * 1000;
    const days = Math.floor(localMs / 86_400_000);
    const millisOfDay = localMs - days * 86_400_000;
    const civil = civilFromDays(days);
    const weekday = (((days + 4) % 7) + 7) % 7;
    const hour24 = Math.floor(millisOfDay / 3_600_000);
    const minute = Math.floor((millisOfDay % 3_600_000) / 60_000);
    const second = Math.floor((millisOfDay % 60_000) / 1000);
    const millisecond = millisOfDay % 1000;
    const eraIndex = civil.year <= 0 ? 0 : 1;
    const eraYear = eraIndex === 0 ? 1 - civil.year : civil.year;

    const append = (parts, type, value) => {
      parts.push({ type, value: String(value) });
    };
    const literal = (parts, text) => {
      if (text === "") return;
      const last = parts[parts.length - 1];
      if (last !== undefined && last.type === "literal") last.value += text;
      else parts.push({ type: "literal", value: text });
    };

    const dateParts = [];
    const hasMonth = options.month !== undefined;
    const hasDay = options.day !== undefined;
    const hasYear = options.year !== undefined;
    const monthText = () => {
      if (options.month === "long" || options.month === "short" || options.month === "narrow") {
        return locale.months[options.month][civil.month - 1];
      }
      return options.month === "2-digit" ? pad2(civil.month) : String(civil.month);
    };
    const dayText = () => options.day === "2-digit" ? pad2(civil.day) : String(civil.day);
    const yearText = () => options.year === "2-digit"
      ? pad2(eraYear % 100)
      : String(eraYear);
    const monthTextual =
      options.month === "long" || options.month === "short" || options.month === "narrow";

    if (options.weekday !== undefined) {
      append(dateParts, "weekday", locale.weekdays[options.weekday][weekday]);
    }
    if (hasMonth) {
      if (options.weekday !== undefined) literal(dateParts, ", ");
      if (monthTextual) {
        append(dateParts, "month", monthText());
        if (hasDay) {
          literal(dateParts, " ");
          append(dateParts, "day", dayText());
        }
        if (hasYear) {
          literal(dateParts, hasDay ? ", " : " ");
          append(dateParts, "year", yearText());
        }
      } else {
        append(dateParts, "month", monthText());
        if (hasDay) {
          literal(dateParts, "/");
          append(dateParts, "day", dayText());
        }
        if (hasYear) {
          literal(dateParts, "/");
          append(dateParts, "year", yearText());
        }
      }
    } else if (hasDay) {
      if (options.weekday !== undefined) literal(dateParts, ", ");
      append(dateParts, "day", dayText());
      if (hasYear) {
        literal(dateParts, "/");
        append(dateParts, "year", yearText());
      }
    } else if (hasYear) {
      if (options.weekday !== undefined) literal(dateParts, ", ");
      append(dateParts, "year", yearText());
    }
    if (options.era !== undefined) {
      if (dateParts.length > 0) literal(dateParts, " ");
      append(dateParts, "era", locale.eras[options.era][eraIndex]);
    }

    const timeParts = [];
    const hourCycle = formatter._hourCycle;
    const hour12Mode = hourCycle === "h11" || hourCycle === "h12";
    const dayPeriod = hour24 < 12 ? "am" : "pm";
    const hasHour = options.hour !== undefined;
    const hasMinute = options.minute !== undefined;
    const hasSecond = options.second !== undefined;
    let dayPeriodText;
    let shownHour = hour24;
    if (hourCycle === "h11") shownHour = hour24 % 12;
    else if (hourCycle === "h12") shownHour = hour24 % 12 === 0 ? 12 : hour24 % 12;
    else if (hourCycle === "h24") shownHour = hour24 === 0 ? 24 : hour24;
    const hourText = () => {
      if (hourCycle === "h23" || hourCycle === "h24" || options.hour === "2-digit") {
        return pad2(shownHour);
      }
      return String(shownHour);
    };
    const minuteText = () => options.minute === "2-digit" ? pad2(minute) : String(minute);
    const secondText = () => options.second === "2-digit" ? pad2(second) : String(second);

    if (hasHour) {
      append(timeParts, "hour", hourText());
      if (hasMinute) {
        literal(timeParts, ":");
        append(timeParts, "minute", minuteText());
      }
      if (hasSecond) {
        literal(timeParts, ":");
        append(timeParts, "second", secondText());
      }
      if (formatter._fractionalSecondDigits !== undefined) {
        if (hasSecond || hasMinute) literal(timeParts, ".");
        const text = String(millisecond).padStart(3, "0")
          .slice(0, formatter._fractionalSecondDigits);
        append(timeParts, "fractionalSecond", text);
      }
      if (hour12Mode) {
        literal(timeParts, " ");
        dayPeriodText = options.dayPeriod !== undefined
          ? formatDayPeriod(options.dayPeriod, hour24, minute, second, hasMinute, hasSecond)
          : locale.dayPeriods[dayPeriod];
        append(timeParts, "dayPeriod", dayPeriodText);
      }
    } else if (hasMinute) {
      append(timeParts, "minute", minuteText());
      if (hasSecond) {
        literal(timeParts, ":");
        append(timeParts, "second", secondText());
      }
      if (formatter._fractionalSecondDigits !== undefined) {
        if (hasSecond) literal(timeParts, ".");
        const text = String(millisecond).padStart(3, "0")
          .slice(0, formatter._fractionalSecondDigits);
        append(timeParts, "fractionalSecond", text);
      }
    } else if (hasSecond) {
      append(timeParts, "second", secondText());
      if (formatter._fractionalSecondDigits !== undefined) {
        literal(timeParts, ".");
        const text = String(millisecond).padStart(3, "0")
          .slice(0, formatter._fractionalSecondDigits);
        append(timeParts, "fractionalSecond", text);
      }
    } else if (formatter._fractionalSecondDigits !== undefined) {
      const text = String(millisecond).padStart(3, "0")
        .slice(0, formatter._fractionalSecondDigits);
      append(timeParts, "fractionalSecond", text);
    }
    if (!hasHour && options.dayPeriod !== undefined) {
      dayPeriodText = formatDayPeriod(
        options.dayPeriod,
        hour24,
        minute,
        second,
        hasMinute,
        hasSecond,
      );
      if (timeParts.length > 0) literal(timeParts, " ");
      append(timeParts, "dayPeriod", dayPeriodText);
    }

    const parts = [];
    if (dateParts.length > 0 && timeParts.length > 0) {
      const weekdayOnly = options.weekday !== undefined && !hasMonth && !hasDay && !hasYear &&
        options.era === undefined &&
        (hasHour || hasMinute || hasSecond || formatter._fractionalSecondDigits !== undefined);
      const useAt = options.month === "long" ||
        formatter._dateStyle === "full" || formatter._dateStyle === "long";
      for (const part of dateParts) parts.push(part);
      literal(parts, weekdayOnly ? " " : useAt ? " at " : ", ");
      for (const part of timeParts) parts.push(part);
    } else if (dateParts.length > 0) {
      for (const part of dateParts) parts.push(part);
    } else if (timeParts.length > 0) {
      for (const part of timeParts) parts.push(part);
    }

    let tzName;
    if (options.timeZoneName !== undefined) {
      tzName = displayTimeZoneName(
        data,
        formatter._zone,
        options.timeZoneName,
        offsetSeconds,
        dst,
      );
      if (parts.length > 0) literal(parts, timeParts.length > 0 ? " " : ", ");
      append(parts, "timeZoneName", tzName);
    }
    return {
      dateParts,
      timeParts,
      tzName,
      eraIndex,
      year: civil.year,
      month: civil.month,
      dayPeriodText,
      parts,
    };
  };

  const buildDateTimeParts = (formatter, epochMs, offsetSeconds, dst) =>
    buildDateTimeSegments(formatter, epochMs, offsetSeconds, dst).parts;

  const sameParts = (left, right) => {
    if (left.length !== right.length) return false;
    for (let index = 0; index < left.length; index += 1) {
      if (left[index].type !== right[index].type || left[index].value !== right[index].value) {
        return false;
      }
    }
    return true;
  };

  const appendTagged = (out, type, value, source) => {
    out.push({ type, value, source });
  };

  const appendTimeRange = (out, options, fractionalSecondDigits, startSeg, endSeg) => {
    const hasTz = options.timeZoneName !== undefined;
    const canCollapseEnd = options.second === undefined && fractionalSecondDigits === undefined;
    const shareTz = hasTz && canCollapseEnd && startSeg.tzName === endSeg.tzName;
    const shareDayPeriod = options.hour !== undefined && canCollapseEnd &&
      startSeg.dayPeriodText !== undefined &&
      startSeg.dayPeriodText === endSeg.dayPeriodText &&
      (!hasTz || shareTz);

    const startTime = shareDayPeriod ? startSeg.timeParts.slice(0, -2) : startSeg.timeParts;
    const endTime = shareDayPeriod ? endSeg.timeParts.slice(0, -2) : endSeg.timeParts;
    for (const part of startTime) appendTagged(out, part.type, part.value, "startRange");
    if (hasTz && !shareTz) {
      appendTagged(out, "literal", " ", "startRange");
      appendTagged(out, "timeZoneName", startSeg.tzName, "startRange");
    }
    appendTagged(out, "literal", RANGE_SEPARATOR, "shared");
    for (const part of endTime) appendTagged(out, part.type, part.value, "endRange");
    if (shareDayPeriod) {
      appendTagged(out, "literal", " ", "shared");
      appendTagged(out, "dayPeriod", startSeg.dayPeriodText, "shared");
    }
    if (shareTz) {
      appendTagged(out, "literal", " ", "shared");
      appendTagged(out, "timeZoneName", startSeg.tzName, "shared");
    } else if (hasTz) {
      appendTagged(out, "literal", " ", "endRange");
      appendTagged(out, "timeZoneName", endSeg.tzName, "endRange");
    }
  };

  // Follows ECMA-402 PartitionDateTimeRangePattern with CLDR 48.0 en range collapsing.
  const buildDateTimeRangeParts = (formatter, startMs, endMs) => {
    const startZone = opZoneOffset(formatter._zone, startMs);
    const endZone = opZoneOffset(formatter._zone, endMs);
    const startSeg = buildDateTimeSegments(formatter, startMs, startZone.offset, startZone.dst);
    const endSeg = buildDateTimeSegments(formatter, endMs, endZone.offset, endZone.dst);

    if (sameParts(startSeg.parts, endSeg.parts)) {
      return startSeg.parts.map((part) => ({
        type: part.type,
        value: part.value,
        source: "shared",
      }));
    }

    const options = formatter._formatFields;
    const hasDate = startSeg.dateParts.length > 0;
    const hasTime = startSeg.timeParts.length > 0;
    const hasTz = options.timeZoneName !== undefined;
    const out = [];

    if (hasDate && hasTime && sameParts(startSeg.dateParts, endSeg.dateParts)) {
      for (const part of startSeg.dateParts) appendTagged(out, part.type, part.value, "shared");
      appendTagged(out, "literal", ", ", "shared");
      appendTimeRange(out, options, formatter._fractionalSecondDigits, startSeg, endSeg);
      return out;
    }

    if (!hasDate && hasTime) {
      appendTimeRange(out, options, formatter._fractionalSecondDigits, startSeg, endSeg);
      return out;
    }

    if (hasDate && !hasTime && !hasTz) {
      const hasEra = options.era !== undefined;
      const hasYear = options.year !== undefined;
      const hasDay = options.day !== undefined;
      const monthTextual =
        options.month === "long" || options.month === "short" || options.month === "narrow";
      const sameEra = !hasEra || startSeg.eraIndex === endSeg.eraIndex;
      const sameYear = !hasYear || startSeg.year === endSeg.year;

      if (monthTextual && sameEra && sameYear && startSeg.month === endSeg.month &&
          hasDay && options.weekday === undefined) {
        appendTagged(out, "month", startSeg.dateParts[0].value, "shared");
        appendTagged(out, "literal", " ", "shared");
        appendTagged(out, "day", startSeg.dateParts[2].value, "startRange");
        appendTagged(out, "literal", RANGE_SEPARATOR, "shared");
        appendTagged(out, "day", endSeg.dateParts[2].value, "endRange");
        if (hasYear) {
          appendTagged(out, "literal", ", ", "shared");
          appendTagged(out, "year", startSeg.dateParts[4].value, "shared");
        }
        if (hasEra) {
          appendTagged(out, "literal", " ", "shared");
          appendTagged(out, "era", startSeg.dateParts[hasYear ? 6 : 4].value, "shared");
        }
        return out;
      }
      if (sameEra) {
        const tailCount = monthTextual && sameYear && hasYear
          ? (hasEra ? 4 : 2)
          : (hasEra ? 2 : 0);
        if (tailCount > 0) {
          for (const part of startSeg.dateParts.slice(0, -tailCount)) {
            appendTagged(out, part.type, part.value, "startRange");
          }
          appendTagged(out, "literal", RANGE_SEPARATOR, "shared");
          for (const part of endSeg.dateParts.slice(0, -tailCount)) {
            appendTagged(out, part.type, part.value, "endRange");
          }
          for (const part of startSeg.dateParts.slice(-tailCount)) {
            appendTagged(out, part.type, part.value, "shared");
          }
          return out;
        }
      }
    }

    for (const part of startSeg.parts) appendTagged(out, part.type, part.value, "startRange");
    appendTagged(out, "literal", RANGE_SEPARATOR, "shared");
    for (const part of endSeg.parts) appendTagged(out, part.type, part.value, "endRange");
    return out;
  };

  function DateTimeFormat(locales, options) {
    if (!(this instanceof DateTimeFormat)) return new DateTimeFormat(locales, options);
    const data = getCldr();
    const source = options === undefined || options === null ? {} : Object(options);
    const read = (name) => {
      const value = source[name];
      return value === undefined ? undefined : value;
    };
    const enumOption = (name) => {
      const value = read(name);
      if (value === undefined) return undefined;
      const text = String(value);
      if (!ENUM_VALUES[name].includes(text)) {
        throw new RangeError(
          `Value ${text} out of range for Intl.DateTimeFormat options property ${name}`,
        );
      }
      return text;
    };

    const dateStyle = enumOption("dateStyle");
    const timeStyle = enumOption("timeStyle");
    const timeZoneName = enumOption("timeZoneName");
    const hourCycleOption = enumOption("hourCycle");
    const dayPeriod = enumOption("dayPeriod");
    const rawHour12 = read("hour12");
    const hour12 = rawHour12 === undefined ? undefined : Boolean(rawHour12);
    let fractionalSecondDigits = read("fractionalSecondDigits");
    if (fractionalSecondDigits !== undefined) {
      fractionalSecondDigits = Number(fractionalSecondDigits);
      if (!Number.isInteger(fractionalSecondDigits) ||
          fractionalSecondDigits < 1 || fractionalSecondDigits > 3) {
        throw new RangeError(
          "Value out of range for Intl.DateTimeFormat options property fractionalSecondDigits",
        );
      }
    }
    const requestedTimeZone = read("timeZone");
    const timeZone = requestedTimeZone === undefined
      ? resolveDefaultTimeZone(data)
      : resolveTimeZone(data, requestedTimeZone);

    let calendar = "gregory";
    const rawCalendar = read("calendar");
    if (rawCalendar !== undefined) {
      const text = toStringValue(rawCalendar);
      if (!UNICODE_TYPE_RE.test(text)) {
        throw new RangeError(`Invalid calendar : ${text}`);
      }
      const lower = text.toLowerCase();
      const mapped = CALENDAR_ALIASES[lower] ?? lower;
      if (SUPPORTED_CALENDARS_SET.has(mapped)) calendar = mapped;
    }

    let numberingSystem = "latn";
    const rawNumberingSystem = read("numberingSystem");
    if (rawNumberingSystem !== undefined) {
      const text = toStringValue(rawNumberingSystem);
      if (!UNICODE_TYPE_RE.test(text)) {
        throw new RangeError(`Invalid numberingSystem : ${text}`);
      }
      const lower = text.toLowerCase();
      if (SUPPORTED_NUMBERING_SYSTEMS_SET.has(lower)) numberingSystem = lower;
    }

    let fields = {};
    let formatFields = {};
    let hourCycle;
    if (dateStyle !== undefined || timeStyle !== undefined) {
      for (const name of [
        "weekday", "era", "year", "month", "day", "hour", "minute", "second",
        "timeZoneName", "fractionalSecondDigits", "dayPeriod",
      ]) {
        if (read(name) !== undefined) throw new TypeError("Invalid option : option");
      }
      if (dateStyle !== undefined) Object.assign(formatFields, DATE_STYLES[dateStyle]);
      if (timeStyle !== undefined) {
        Object.assign(formatFields, TIME_STYLES[timeStyle]);
        if (hour12 !== undefined) hourCycle = hour12 ? "h12" : "h23";
        else if (hourCycleOption !== undefined) hourCycle = hourCycleOption;
        else hourCycle = "h12";
      }
    } else {
      fields = {
        weekday: enumOption("weekday"),
        era: enumOption("era"),
        year: enumOption("year"),
        month: enumOption("month"),
        day: enumOption("day"),
        hour: enumOption("hour"),
        minute: enumOption("minute"),
        second: enumOption("second"),
      };
      const hasHour = fields.hour !== undefined;
      if (hasHour) {
        if (hour12 !== undefined) hourCycle = hour12 ? "h12" : "h23";
        else if (hourCycleOption !== undefined) hourCycle = hourCycleOption;
        else hourCycle = "h12";
        if (hourCycle === "h23" || hourCycle === "h24") fields.hour = "2-digit";
      }
      if (dayPeriod !== undefined && (!hasHour || hourCycle === "h11" || hourCycle === "h12")) {
        fields.dayPeriod = dayPeriod;
      }
      if (fractionalSecondDigits !== undefined && fields.second === undefined &&
          (hasHour || fields.minute !== undefined)) {
        fields.second = "2-digit";
      }
      const hasMinute = fields.minute !== undefined;
      const hasSecond = fields.second !== undefined;
      const pairedMinuteSecond = hasHour || (hasMinute && hasSecond);
      if (hasMinute) fields.minute = pairedMinuteSecond ? "2-digit" : "numeric";
      if (hasSecond) fields.second = pairedMinuteSecond ? "2-digit" : "numeric";
      const hasDate = fields.year !== undefined || fields.month !== undefined ||
        fields.day !== undefined;
      const hasTime = hasHour || hasMinute || hasSecond ||
        fractionalSecondDigits !== undefined || fields.dayPeriod !== undefined;
      if (fields.weekday === undefined && !hasDate && !hasTime) {
        fields.year = "numeric";
        fields.month = "numeric";
        fields.day = "numeric";
      }
      formatFields = { ...fields };
      if (timeZoneName !== undefined) formatFields.timeZoneName = timeZoneName;
    }
    this._locale = resolveLocale(locales);
    this._calendar = calendar;
    this._numberingSystem = numberingSystem;
    this._fields = fields;
    this._formatFields = formatFields;
    this._fractionalSecondDigits = dateStyle === undefined && timeStyle === undefined
      ? fractionalSecondDigits
      : undefined;
    this._dateStyle = dateStyle;
    this._timeStyle = timeStyle;
    this._timeZone = timeZone.resolved;
    this._zone = timeZone.zone;
    this._hourCycle = hourCycle;
  }
  DateTimeFormat.supportedLocalesOf = supportedLocalesOf;
  Object.defineProperty(DateTimeFormat.prototype, "format", {
    configurable: true,
    enumerable: false,
    get() {
      if (!(this instanceof DateTimeFormat)) {
        throw new TypeError(
          "Method get Intl.DateTimeFormat.prototype.format called on incompatible receiver",
        );
      }
      if (this._boundFormat === undefined) {
        const formatter = this;
        const bound = (value) => {
          const epochMs = toEpochMs(value);
          const { offset, dst } = opZoneOffset(formatter._zone, epochMs);
          return buildDateTimeParts(formatter, epochMs, offset, dst)
            .map((part) => part.value).join("");
        };
        Object.defineProperty(bound, "name", { value: "", configurable: true });
        Object.defineProperty(this, "_boundFormat", {
          value: bound, writable: true, configurable: true,
        });
      }
      return this._boundFormat;
    },
  });
  DateTimeFormat.prototype.formatToParts = function formatToParts(value) {
    const epochMs = toEpochMs(value);
    const { offset, dst } = opZoneOffset(this._zone, epochMs);
    return buildDateTimeParts(this, epochMs, offset, dst);
  };
  DateTimeFormat.prototype.formatRange = function formatRange(startDate, endDate) {
    if (!(this instanceof DateTimeFormat)) {
      throw new TypeError(
        "Method Intl.DateTimeFormat.prototype.formatRange called on incompatible receiver",
      );
    }
    const [startMs, endMs] = parseRangeEndpoints(startDate, endDate);
    return buildDateTimeRangeParts(this, startMs, endMs).map((part) => part.value).join("");
  };
  DateTimeFormat.prototype.formatRangeToParts = function formatRangeToParts(startDate, endDate) {
    if (!(this instanceof DateTimeFormat)) {
      throw new TypeError(
        "Method Intl.DateTimeFormat.prototype.formatRangeToParts called on incompatible receiver",
      );
    }
    const [startMs, endMs] = parseRangeEndpoints(startDate, endDate);
    return buildDateTimeRangeParts(this, startMs, endMs);
  };
  DateTimeFormat.prototype.resolvedOptions = function resolvedOptions() {
    const result = {
      locale: this._locale || "en-US",
      calendar: this._calendar || "gregory",
      numberingSystem: this._numberingSystem || "latn",
    };
    if (this._timeZone !== undefined) result.timeZone = this._timeZone;
    if (this._hourCycle !== undefined) {
      result.hourCycle = this._hourCycle;
      result.hour12 = this._hourCycle === "h11" || this._hourCycle === "h12";
    }
    if (this._dateStyle !== undefined || this._timeStyle !== undefined) {
      if (this._dateStyle !== undefined) result.dateStyle = this._dateStyle;
      if (this._timeStyle !== undefined) result.timeStyle = this._timeStyle;
      return result;
    }
    const fields = this._fields;
    for (const name of [
      "weekday", "era", "year", "month", "day",
      "dayPeriod", "hour", "minute", "second",
    ]) {
      if (fields[name] !== undefined) result[name] = fields[name];
    }
    if (this._fractionalSecondDigits !== undefined) {
      result.fractionalSecondDigits = this._fractionalSecondDigits;
    }
    if (this._formatFields.timeZoneName !== undefined) {
      result.timeZoneName = this._formatFields.timeZoneName;
    }
    return result;
  };
  Object.defineProperty(intl, "DateTimeFormat", {
    value: DateTimeFormat, writable: true, configurable: true,
  });

  // Shared ECMA-402 option, locale, and exact-decimal rounding helpers.
  const coerceOptions = (options) => {
    if (options === undefined) return Object.create(null);
    if (options === null) {
      throw new TypeError("Cannot convert undefined or null to object");
    }
    return Object(options);
  };

  const getOptionsObject = (options) => {
    if (options === undefined) return Object.create(null);
    if (options === null || (typeof options !== "object" && typeof options !== "function")) {
      throw new TypeError("Options must be an object");
    }
    return options;
  };

  const readEnumOption = (source, prop, values, fallback, ctorName) => {
    const raw = source[prop];
    if (raw === undefined) return fallback;
    const text = toStringValue(raw);
    if (!values.includes(text)) {
      throw new RangeError(`Value ${text} out of range for ${ctorName} options property ${prop}`);
    }
    return text;
  };

  const readNumberOption = (source, prop, min, max, fallback) => {
    const raw = source[prop];
    if (raw === undefined) return fallback;
    const value = +raw;
    if (Number.isNaN(value) || value < min || value > max) {
      throw new RangeError(`${prop} value is out of range.`);
    }
    return Math.floor(value);
  };

  const resolveIntlLocale = (locales) => {
    const tags = canonicalizeLocaleList(locales);
    if (tags.length === 0) return "en-US";
    return tags[0].base;
  };

  const extractLocaleNu = (locales) => {
    const tags = canonicalizeLocaleList(locales);
    if (tags.length === 0) return undefined;
    const match = /-u-(?:[a-z0-9-]+-)?nu-([a-z0-9]{3,8})(?:-|$)/i.exec(tags[0].full);
    if (!match) return undefined;
    const lower = match[1].toLowerCase();
    return SUPPORTED_NUMBERING_SYSTEMS_SET.has(lower) ? lower : undefined;
  };

  const resolveNumberingSystemOption = (locales, source) => {
    let numberingSystem = extractLocaleNu(locales) ?? "latn";
    if (source.numberingSystem !== undefined) {
      const text = toStringValue(source.numberingSystem);
      if (!UNICODE_TYPE_RE.test(text)) {
        throw new RangeError(`Invalid numberingSystem : ${text}`);
      }
      const lower = text.toLowerCase();
      if (SUPPORTED_NUMBERING_SYSTEMS_SET.has(lower)) numberingSystem = lower;
    }
    return numberingSystem;
  };

  const localeParts = (locale) => {
    const parts = locale.split("-");
    const lang = (parts[0] || "en").toLowerCase();
    let script;
    let region;
    for (let i = 1; i < parts.length; i += 1) {
      const p = parts[i];
      if (!script && p.length === 4) script = p;
      else if (!region && (p.length === 2 || /^\d{3}$/.test(p))) region = p.toUpperCase();
    }
    return { lang, script, region };
  };

  // Lookup helper: tries lang-script-region, lang-region, lang-script, lang, then fallbackKey.
  const lookupLocaleTable = (table, locale, fallbackKey = "en") => {
    const { lang, script, region } = localeParts(locale);
    if (script && region && table[`${lang}-${script}-${region}`] !== undefined) {
      return table[`${lang}-${script}-${region}`];
    }
    if (region && table[`${lang}-${region}`] !== undefined) return table[`${lang}-${region}`];
    if (script && table[`${lang}-${script}`] !== undefined) return table[`${lang}-${script}`];
    if (table[lang] !== undefined) return table[lang];
    return table[fallbackKey];
  };

  // Exact base-10 decimal representation:
  //   { kind: "nan", negative: false }
  //   { kind: "infinity", negative: boolean }
  //   { kind: "finite", negative: boolean, digits: string, mag: number }
  // For nonzero finite values, `digits` has no leading or trailing zeros, and the exact
  // value is (-1)^negative * (digits[0].digits[1..] * 10^mag). For zero, digits="0", mag=0.
  const parseDecimalString = (text, negative) => {
    let str = text;
    let exp = 0;
    const eIdx = str.search(/[eE]/);
    if (eIdx !== -1) {
      exp = Number(str.slice(eIdx + 1));
      str = str.slice(0, eIdx);
      if (!Number.isFinite(exp)) {
        return exp > 0
          ? { kind: "infinity", negative }
          : { kind: "finite", negative, digits: "0", mag: 0 };
      }
    }
    const dotIdx = str.indexOf(".");
    let intPart = dotIdx === -1 ? str : str.slice(0, dotIdx);
    const fracPart = dotIdx === -1 ? "" : str.slice(dotIdx + 1);
    intPart = intPart.replace(/^0+/, "");
    const combined = intPart + fracPart;
    const firstNonZero = combined.search(/[1-9]/);
    if (firstNonZero === -1) {
      return { kind: "finite", negative, digits: "0", mag: 0 };
    }
    const mag = intPart.length - 1 - firstNonZero + exp;
    const digits = combined.slice(firstNonZero).replace(/0+$/, "");
    return { kind: "finite", negative, digits, mag };
  };

  const toIntlMathValue = (input) => {
    if (typeof input === "symbol") {
      throw new TypeError("Cannot convert a Symbol value to a number");
    }
    let val = input;
    if (val !== null && typeof val === "object") {
      // ECMA-402 ToIntlMathematicalValue calls ToPrimitive(input, number).
      const primFn = val[Symbol.toPrimitive];
      if (primFn !== undefined) {
        val = primFn.call(val, "number");
      } else {
        const vOf = val.valueOf;
        val = typeof vOf === "function" ? vOf.call(val) : val;
        if (val !== null && typeof val === "object") {
          const toS = val.toString;
          val = typeof toS === "function" ? toS.call(val) : String(val);
        }
      }
      if (typeof val === "symbol") {
        throw new TypeError("Cannot convert a Symbol value to a number");
      }
    }
    if (typeof val === "bigint") {
      const negative = val < 0n;
      const absStr = (negative ? -val : val).toString();
      if (absStr === "0") return { kind: "finite", negative: false, digits: "0", mag: 0 };
      const digits = absStr.replace(/0+$/, "");
      return { kind: "finite", negative, digits, mag: absStr.length - 1 };
    }
    if (typeof val === "string") {
      const trimmed = val.trim();
      if (trimmed === "") return { kind: "finite", negative: false, digits: "0", mag: 0 };
      if (trimmed === "Infinity" || trimmed === "+Infinity") {
        return { kind: "infinity", negative: false };
      }
      if (trimmed === "-Infinity") return { kind: "infinity", negative: true };
      const decMatch = /^([+-]?)(?:(\d+(?:\.\d*)?|\.\d+)(?:[eE]([+-]?\d+))?)$/.exec(trimmed);
      if (decMatch !== null) {
        const negative = decMatch[1] === "-";
        if (!Number.isFinite(Number(trimmed))) {
          return { kind: "infinity", negative };
        }
        const body = decMatch[3] !== undefined ? `${decMatch[2]}e${decMatch[3]}` : decMatch[2];
        return parseDecimalString(body, negative);
      }
    }
    const num = Number(val);
    if (Number.isNaN(num)) return { kind: "nan", negative: false };
    if (!Number.isFinite(num)) return { kind: "infinity", negative: num < 0 };
    if (num === 0) return { kind: "finite", negative: Object.is(num, -0), digits: "0", mag: 0 };
    const negative = num < 0;
    return parseDecimalString(String(negative ? -num : num), negative);
  };

  const shouldRoundUp = (remState, negative, isOdd, mode) => {
    if (remState === 0) return false;
    switch (mode) {
      case "expand": return true;
      case "trunc": return false;
      case "ceil": return !negative;
      case "floor": return negative;
      case "halfExpand": return remState >= 2;
      case "halfTrunc": return remState === 3;
      case "halfCeil": return remState === 3 || (remState === 2 && !negative);
      case "halfFloor": return remState === 3 || (remState === 2 && negative);
      case "halfEven": return remState === 3 || (remState === 2 && isOdd);
      default: return remState >= 2;
    }
  };

  const addOneDecimal = (str) => {
    const chars = str.split("");
    for (let i = chars.length - 1; i >= 0; i -= 1) {
      const d = chars[i].charCodeAt(0) - 48;
      if (d < 9) {
        chars[i] = String(d + 1);
        return chars.join("");
      }
      chars[i] = "0";
    }
    return "1" + chars.join("");
  };

  // Rounds a finite decimal value to the 10^scale place with the given roundingIncrement and mode.
  // Returns { intDigits, fracDigits, mag, isZero } where intDigits has no leading zeros (except "0")
  // and fracDigits has length max(0, -scale).
  const roundToScale = (dec, scale, mode, increment) => {
    const { negative, digits, mag } = dec;
    const fracLen = scale < 0 ? -scale : 0;

    if (digits === "0") {
      return { intDigits: "0", fracDigits: "0".repeat(fracLen), mag: 0, isZero: true };
    }

    const keepLen = mag - scale + 1;
    let kept;
    let remState; // 0 = exact, 1 = (0, 0.5), 2 = 0.5, 3 = (0.5, 1)
    if (keepLen <= 0) {
      kept = "0";
      if (keepLen < 0) {
        remState = 1;
      } else {
        const d0 = digits.charCodeAt(0) - 48;
        if (d0 < 5) remState = 1;
        else if (d0 === 5 && digits.length === 1) remState = 2;
        else remState = 3;
      }
    } else if (keepLen >= digits.length) {
      kept = digits + "0".repeat(keepLen - digits.length);
      remState = 0;
    } else {
      kept = digits.slice(0, keepLen);
      const d0 = digits.charCodeAt(keepLen) - 48;
      if (d0 < 5) remState = 1;
      else if (d0 === 5 && keepLen + 1 === digits.length) remState = 2;
      else remState = 3;
    }

    let roundedStr;
    if (increment === 1) {
      const isOdd = ((kept.charCodeAt(kept.length - 1) - 48) & 1) === 1;
      const up = shouldRoundUp(remState, negative, isOdd, mode);
      roundedStr = up ? (kept === "0" ? "1" : addOneDecimal(kept)) : kept;
    } else {
      const inc = BigInt(increment);
      const nVal = BigInt(kept);
      const q = nVal / inc;
      const r = nVal % inc;
      let effRem;
      if (r === 0n && remState === 0) {
        effRem = 0;
      } else {
        const twice = r * 2n;
        if (twice + 1n < inc) effRem = 1;
        else if (twice + 1n === inc) effRem = remState === 0 ? 1 : remState;
        else if (twice === inc) effRem = remState === 0 ? 2 : 3;
        else effRem = 3;
      }
      const up = shouldRoundUp(effRem, negative, (q & 1n) === 1n, mode);
      roundedStr = ((up ? q + 1n : q) * inc).toString();
    }

    if (roundedStr === "0") {
      return { intDigits: "0", fracDigits: "0".repeat(fracLen), mag: 0, isZero: true };
    }
    const newMag = roundedStr.length - 1 + scale;
    if (scale >= 0) {
      return {
        intDigits: roundedStr + "0".repeat(scale),
        fracDigits: "",
        mag: newMag,
        isZero: false,
      };
    }
    if (roundedStr.length <= fracLen) {
      return {
        intDigits: "0",
        fracDigits: "0".repeat(fracLen - roundedStr.length) + roundedStr,
        mag: newMag,
        isZero: false,
      };
    }
    const split = roundedStr.length - fracLen;
    return {
      intDigits: roundedStr.slice(0, split),
      fracDigits: roundedStr.slice(split),
      mag: newMag,
      isZero: false,
    };
  };

  const toRawFixed = (dec, minFrac, maxFrac, mode, increment) => {
    const res = roundToScale(dec, -maxFrac, mode, increment);
    let frac = res.fracDigits;
    while (frac.length > minFrac && frac.endsWith("0")) {
      frac = frac.slice(0, -1);
    }
    return {
      intDigits: res.intDigits,
      fracDigits: frac,
      mag: res.mag,
      isZero: res.isZero,
      roundingMagnitude: -maxFrac,
    };
  };

  const toRawPrecision = (dec, minSig, maxSig, mode) => {
    if (dec.digits === "0") {
      return {
        intDigits: "0",
        fracDigits: minSig > 1 ? "0".repeat(minSig - 1) : "",
        mag: 0,
        isZero: true,
        roundingMagnitude: -(maxSig - 1),
      };
    }
    let scale = dec.mag - maxSig + 1;
    let res = roundToScale(dec, scale, mode, 1);
    // If rounding carried into a higher power of 10 (e.g. 9.99 -> 10.0), re-round at scale + 1.
    if (!res.isZero && res.mag > dec.mag) {
      scale = res.mag - maxSig + 1;
      res = roundToScale(dec, scale, mode, 1);
    }
    const effMag = res.isZero ? 0 : res.mag;
    const minFracNeeded = Math.max(0, minSig - (effMag + 1));
    let frac = res.fracDigits;
    if (frac.length < minFracNeeded) {
      frac += "0".repeat(minFracNeeded - frac.length);
    } else {
      while (frac.length > minFracNeeded && frac.endsWith("0")) {
        frac = frac.slice(0, -1);
      }
    }
    return {
      intDigits: res.intDigits,
      fracDigits: frac,
      mag: effMag,
      isZero: res.isZero,
      roundingMagnitude: effMag - maxSig + 1,
    };
  };

  const formatNumericToString = (cfg, dec) => {
    let result;
    if (cfg.roundingType === "significantDigits") {
      result = toRawPrecision(dec, cfg.minSig, cfg.maxSig, cfg.roundingMode);
    } else if (cfg.roundingType === "fractionDigits") {
      result = toRawFixed(dec, cfg.minFrac, cfg.maxFrac, cfg.roundingMode, cfg.roundingIncrement);
    } else {
      const sRes = toRawPrecision(dec, cfg.minSig, cfg.maxSig, cfg.roundingMode);
      const fRes = toRawFixed(
        dec,
        cfg.minFrac,
        cfg.maxFrac,
        cfg.roundingMode,
        cfg.roundingIncrement,
      );
      if (cfg.roundingType === "morePrecision") {
        result = sRes.roundingMagnitude <= fRes.roundingMagnitude ? sRes : fRes;
      } else {
        result = sRes.roundingMagnitude <= fRes.roundingMagnitude ? fRes : sRes;
      }
    }
    let fracDigits = result.fracDigits;
    if (cfg.trailingZeroDisplay === "stripIfInteger" && fracDigits.length > 0 &&
        /^0+$/.test(fracDigits)) {
      fracDigits = "";
    }
    let intDigits = result.intDigits;
    if (intDigits.length < cfg.minInt) {
      intDigits = "0".repeat(cfg.minInt - intDigits.length) + intDigits;
    }
    return {
      intDigits,
      fracDigits,
      mag: result.mag,
      isZero: result.isZero,
    };
  };

  const VALID_ROUNDING_INCREMENTS = new Set([
    1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000,
  ]);
  const VALID_ROUNDING_MODES = [
    "ceil", "floor", "expand", "trunc",
    "halfCeil", "halfFloor", "halfExpand", "halfTrunc", "halfEven",
  ];

  // Implements ECMA-402 SetNumberFormatDigitOptions (shared by NumberFormat and PluralRules).
  const resolveDigitOptions = (source, mnfdDefault, mxfdDefault, notation, ctorName) => {
    const minInt = readNumberOption(source, "minimumIntegerDigits", 1, 21, 1);
    const rawMnfd = source.minimumFractionDigits;
    const rawMxfd = source.maximumFractionDigits;
    const rawMnsd = source.minimumSignificantDigits;
    const rawMxsd = source.maximumSignificantDigits;

    const roundingIncrement = readNumberOption(source, "roundingIncrement", 1, 5000, 1);
    if (!VALID_ROUNDING_INCREMENTS.has(roundingIncrement)) {
      throw new RangeError(
        `Value ${roundingIncrement} out of range for ${ctorName} options property roundingIncrement`,
      );
    }
    const roundingMode = readEnumOption(
      source,
      "roundingMode",
      VALID_ROUNDING_MODES,
      "halfExpand",
      ctorName,
    );
    const roundingPriority = readEnumOption(
      source,
      "roundingPriority",
      ["auto", "morePrecision", "lessPrecision"],
      "auto",
      ctorName,
    );
    const trailingZeroDisplay = readEnumOption(
      source,
      "trailingZeroDisplay",
      ["auto", "stripIfInteger"],
      "auto",
      ctorName,
    );

    const hasSd = rawMnsd !== undefined || rawMxsd !== undefined;
    const hasFd = rawMnfd !== undefined || rawMxfd !== undefined;
    const compactDefault = !hasSd && !hasFd && notation === "compact" && roundingPriority === "auto";
    const needSd = hasSd || roundingPriority !== "auto" || compactDefault;
    const needFd = hasFd || roundingPriority !== "auto" || compactDefault || (!hasSd && !hasFd);
    const resolvedPriority = compactDefault ? "morePrecision" : roundingPriority;

    let minSig;
    let maxSig;
    if (needSd) {
      if (compactDefault) {
        minSig = 1;
        maxSig = 2;
      } else if (hasSd) {
        minSig = readNumberOption(source, "minimumSignificantDigits", 1, 21, 1);
        maxSig = readNumberOption(source, "maximumSignificantDigits", minSig, 21, 21);
      } else {
        minSig = 1;
        maxSig = 21;
      }
    }

    let minFrac;
    let maxFrac;
    if (needFd) {
      if (compactDefault) {
        minFrac = 0;
        maxFrac = 0;
      } else if (hasFd) {
        const parsedMnfd = readNumberOption(source, "minimumFractionDigits", 0, 100, undefined);
        const parsedMxfd = readNumberOption(source, "maximumFractionDigits", 0, 100, undefined);
        if (parsedMnfd === undefined) {
          minFrac = Math.min(mnfdDefault, parsedMxfd);
          maxFrac = parsedMxfd;
        } else if (parsedMxfd === undefined) {
          minFrac = parsedMnfd;
          maxFrac = Math.max(mxfdDefault, parsedMnfd);
        } else {
          if (parsedMnfd > parsedMxfd) {
            throw new RangeError("maximumFractionDigits value is out of range.");
          }
          minFrac = parsedMnfd;
          maxFrac = parsedMxfd;
        }
      } else {
        minFrac = mnfdDefault;
        maxFrac = mxfdDefault;
      }
    }

    let roundingType;
    if (needSd && needFd) {
      if (resolvedPriority === "auto") {
        roundingType = "significantDigits";
        minFrac = undefined;
        maxFrac = undefined;
      } else {
        roundingType = resolvedPriority;
      }
    } else if (needSd) {
      roundingType = "significantDigits";
    } else {
      roundingType = "fractionDigits";
    }

    if (roundingIncrement !== 1) {
      if (roundingType !== "fractionDigits") {
        throw new TypeError("RoundingType is not fractionDigits");
      }
      if (minFrac !== maxFrac) {
        throw new RangeError("maximumFractionDigits value is out of range.");
      }
    }

    return {
      minInt,
      minFrac,
      maxFrac,
      minSig,
      maxSig,
      roundingIncrement,
      roundingMode,
      roundingPriority: resolvedPriority,
      roundingType,
      trailingZeroDisplay,
    };
  };

  // ISO 4217 minor-unit currency digits matching Node.js v26.13.1 (default: 2).
  const CURRENCY_DIGITS_0 = new Set([
    "AFN", "ALL", "BIF", "CLP", "COP", "DJF", "GNF", "HUF", "IDR", "IQD", "IRR",
    "ISK", "JPY", "KMF", "KPW", "KRW", "LAK", "LBP", "MGA", "MMK", "PKR", "PYG",
    "RWF", "SLL", "SOS", "SYP", "UGX", "VND", "VUV", "XAF", "XOF", "XPF", "YER",
  ]);
  const CURRENCY_DIGITS_3 = new Set(["BHD", "JOD", "KWD", "LYD", "OMR", "TND"]);
  const currencyMinorDigits = (code) =>
    CURRENCY_DIGITS_0.has(code) ? 0 : CURRENCY_DIGITS_3.has(code) ? 3 : 2;

  const BASE_CURRENCY_SYMBOLS = {
    USD: "$", EUR: "\u20ac", GBP: "\u00a3", JPY: "\u00a5", CNY: "CN\u00a5", KRW: "\u20a9",
    CAD: "CA$", AUD: "A$", HKD: "HK$", INR: "\u20b9", BRL: "R$", MXN: "MX$",
    TWD: "NT$", VND: "\u20ab", ILS: "\u20aa", PHP: "\u20b1", NGN: "\u20a6", UAH: "\u20b4",
  };
  const NARROW_CURRENCY_SYMBOLS = {
    USD: "$", EUR: "\u20ac", GBP: "\u00a3", JPY: "\u00a5", CNY: "\u00a5", KRW: "\u20a9",
    CAD: "$", AUD: "$", HKD: "$", INR: "\u20b9", RUB: "\u20bd", BRL: "R$",
    MXN: "$", TWD: "$", VND: "\u20ab", CLP: "$", PLN: "z\u0142", SEK: "kr",
    NOK: "kr", DKK: "kr", TRY: "\u20ba", THB: "\u0e3f", SGD: "$", NZD: "$",
    ARS: "$", COP: "$", ILS: "\u20aa", PHP: "\u20b1", NGN: "\u20a6", UAH: "\u20b4",
    HUF: "Ft", CZK: "K\u010d", ZAR: "R", MYR: "RM", IDR: "Rp",
  };

  const INVARIANT_CURRENCY_NOUNS = new Set([
    "yen", "yuan", "won", "dong", "baht", "rand", "zloty", "forint", "ringgit",
    "rupiah", "taka", "kip", "kyat", "riel", "birr", "cedi", "naira", "kwacha",
    "pula", "kwanza", "tenge", "som", "manat", "dram", "lari", "leu", "lek",
    "vatu", "tala", "kina", "kuna", "lev",
  ]);
  const IRREGULAR_CURRENCY_PLURALS = {
    real: "reais", krona: "kronor", krone: "kroner", penny: "pence",
  };

  const formatEnglishCurrencyName = (code, pluralCat) => {
    const raw = getDisplayNamesData().currencies[code];
    if (raw === undefined) return code;
    const words = raw.split(" ");
    const lastIdx = words.length - 1;
    const lowerLast = words[lastIdx].toLowerCase();
    // Lowercase trailing noun (and "euro"/"pound"/etc.) matching CLDR en currency unit names.
    if (words.length === 1) {
      words[0] = lowerLast;
    } else {
      words[lastIdx] = lowerLast;
    }
    if (pluralCat !== "one" && !INVARIANT_CURRENCY_NOUNS.has(lowerLast)) {
      words[lastIdx] = IRREGULAR_CURRENCY_PLURALS[lowerLast] ??
        (lowerLast.endsWith("s") ? lowerLast : `${lowerLast}s`);
    }
    return words.join(" ");
  };

  // Localized currency display names for major currencies in non-English locales:
  // string (invariant) or [one, other] (or [one, few, many] for ru).
  const LOCALE_CURRENCY_NAMES = {
    de: {
      USD: "US-Dollar", EUR: "Euro", GBP: "Britische Pfund", JPY: "Japanische Yen",
      CNY: "Renminbi Yuan", CHF: "Schweizer Franken",
    },
    fr: {
      USD: ["dollar des \u00c9tats-Unis", "dollars des \u00c9tats-Unis"],
      EUR: ["euro", "euros"],
      GBP: ["livre sterling", "livres sterling"],
      JPY: ["yen japonais", "yens japonais"],
      CNY: ["yuan renminbi chinois", "yuans renminbi chinois"],
    },
    ja: {
      USD: "\u7c73\u30c9\u30eb", EUR: "\u30e6\u30fc\u30ed", GBP: "\u82f1\u30dd\u30f3\u30c9",
      JPY: "\u5186", CNY: "\u4e2d\u56fd\u4eba\u6c11\u5143", KRW: "\u97d3\u56fd\u30a6\u30a9\u30f3",
    },
    zh: {
      USD: "\u7f8e\u5143", EUR: "\u6b27\u5143", GBP: "\u82f1\u9551",
      JPY: "\u65e5\u5143", CNY: "\u4eba\u6c11\u5e01", KRW: "\u97e9\u5143",
    },
    "zh-TW": {
      USD: "\u7f8e\u5143", EUR: "\u6b50\u5143", GBP: "\u82f1\u938a",
      JPY: "\u65e5\u5713", CNY: "\u4eba\u6c11\u5e63", KRW: "\u97d3\u5143",
    },
    es: {
      USD: ["d\u00f3lar estadounidense", "d\u00f3lares estadounidenses"],
      EUR: ["euro", "euros"],
      GBP: ["libra esterlina", "libras esterlinas"],
      JPY: ["yen", "yenes"],
      CNY: ["yuan", "yuanes"],
    },
    pt: {
      USD: ["D\u00f3lar americano", "D\u00f3lares americanos"],
      EUR: ["Euro", "Euros"],
      GBP: ["Libra esterlina", "Libras esterlinas"],
      JPY: ["Iene japon\u00eas", "Ienes japoneses"],
      CNY: ["Yuan chin\u00eas", "Yuans chineses"],
    },
    it: {
      USD: ["dollaro statunitense", "dollari statunitensi"],
      EUR: ["euro", "euro"],
      GBP: ["sterlina britannica", "sterline britanniche"],
      JPY: ["yen giapponese", "yen giapponesi"],
      CNY: ["renminbi cinese", "renminbi cinesi"],
    },
    ru: {
      USD: { one: "\u0434\u043e\u043b\u043b\u0430\u0440 \u0421\u0428\u0410", few: "\u0434\u043e\u043b\u043b\u0430\u0440\u0430 \u0421\u0428\u0410", many: "\u0434\u043e\u043b\u043b\u0430\u0440\u043e\u0432 \u0421\u0428\u0410", other: "\u0434\u043e\u043b\u043b\u0430\u0440\u0430 \u0421\u0428\u0410" },
      EUR: "\u0435\u0432\u0440\u043e",
      JPY: { one: "\u044f\u043f\u043e\u043d\u0441\u043a\u0430\u044f \u0438\u0435\u043d\u0430", few: "\u044f\u043f\u043e\u043d\u0441\u043a\u0438\u0435 \u0438\u0435\u043d\u044b", many: "\u044f\u043f\u043e\u043d\u0441\u043a\u0438\u0445 \u0438\u0435\u043d", other: "\u044f\u043f\u043e\u043d\u0441\u043a\u043e\u0439 \u0438\u0435\u043d\u044b" },
      RUB: { one: "\u0440\u043e\u0441\u0441\u0438\u0439\u0441\u043a\u0438\u0439 \u0440\u0443\u0431\u043b\u044c", few: "\u0440\u043e\u0441\u0441\u0438\u0439\u0441\u043a\u0438\u0445 \u0440\u0443\u0431\u043b\u044f", many: "\u0440\u043e\u0441\u0441\u0438\u0439\u0441\u043a\u0438\u0445 \u0440\u0443\u0431\u043b\u0435\u0439", other: "\u0440\u043e\u0441\u0441\u0438\u0439\u0441\u043a\u043e\u0433\u043e \u0440\u0443\u0431\u043b\u044f" },
    },
    ko: {
      USD: "\ubbf8\uad6d \ub2ec\ub7ec", EUR: "\uc720\ub85c", GBP: "\uc601\uad6d \ud30c\uc6b4\ub4dc",
      JPY: "\uc77c\ubcf8 \uc5d4\ud654", CNY: "\uc911\uad6d \uc704\uc548\ud654", KRW: "\ub300\ud55c\ubbfc\uad6d \uc6d0",
    },
    nl: { USD: "Amerikaanse dollar", EUR: "euro" },
    sv: { USD: ["amerikansk dollar", "amerikanska dollar"], EUR: "euro" },
    pl: { USD: { one: "dolar ameryka\u0144ski", few: "dolary ameryka\u0144skie", many: "dolar\u00f3w ameryka\u0144skich", other: "dolara ameryka\u0144skiego" }, EUR: "euro" },
    tr: { USD: "ABD dolar\u0131", EUR: "Euro", TRY: "T\u00fcrk liras\u0131" },
  };

  // Compact tiers: array of [minExp, divExp, sep, singularLabel, pluralLabel?, omitOne?]
  const COMPACT_EN_S = [[3, 3, "", "K"], [6, 6, "", "M"], [9, 9, "", "B"], [12, 12, "", "T"]];
  const COMPACT_EN_GB_S = [[3, 3, "", "k"], [6, 6, "", "m"], [9, 9, "", "bn"], [12, 12, "", "tn"]];
  const COMPACT_EN_L = [
    [3, 3, " ", "thousand"], [6, 6, " ", "million"],
    [9, 9, " ", "billion"], [12, 12, " ", "trillion"],
  ];

  // Locale number-formatting configurations matching Node.js v26.13.1 (ICU 78.3 / CLDR 48.0).
  const NUMBER_LOCALES = {
    en: {
      dec: ".", grp: ",", minGrp: 1, minus: "-", nan: "NaN", pct: ["", "%"],
      curPos: "pre", curSpace: "", curNeg: "signPre", acc: true, nameSpace: " ",
      approx: "~", range: ["\u2013", " \u2013 "], rangeCollapse: "none",
      cS: COMPACT_EN_S, cL: COMPACT_EN_L, curSym: {},
    },
    "en-GB": {
      dec: ".", grp: ",", minGrp: 1, minus: "-", nan: "NaN", pct: ["", "%"],
      curPos: "pre", curSpace: "", curNeg: "signPre", acc: true, nameSpace: " ",
      approx: "~", range: ["\u2013", " \u2013 "], rangeCollapse: "none",
      cS: COMPACT_EN_GB_S, cL: COMPACT_EN_L,
      curSym: { USD: "US$", JPY: "JP\u00a5" },
    },
    de: {
      dec: ",", grp: ".", minGrp: 1, minus: "-", nan: "NaN", pct: ["", "\u00a0%"],
      curPos: "post", curSpace: "\u00a0", curNeg: "signPre", acc: false, nameSpace: " ",
      approx: "\u2248", range: ["\u2013", " \u2013 "], rangeCollapse: "post",
      cS: [[6, 6, "\u00a0", "Mio."], [9, 9, "\u00a0", "Mrd."], [12, 12, "\u00a0", "Bio."]],
      cL: [
        [3, 3, " ", "Tausend"], [6, 6, " ", "Million", "Millionen"],
        [9, 9, " ", "Milliarde", "Milliarden"], [12, 12, " ", "Billion", "Billionen"],
      ],
      curSym: { AUD: "AU$" },
    },
    fr: {
      dec: ",", grp: "\u202f", minGrp: 1, minus: "-", nan: "NaN", pct: ["", "\u00a0%"],
      curPos: "post", curSpace: "\u00a0", curNeg: "signPre", acc: true, nameSpace: " ",
      approx: "\u2248", range: ["\u2013", " \u2013 "], rangeCollapse: "post",
      cS: [[3, 3, "\u00a0", "k"], [6, 6, "\u00a0", "M"], [9, 9, "\u00a0", "Md"], [12, 12, "\u00a0", "Bn"]],
      cL: [
        [3, 3, " ", { one: "millier", other: "mille", exact1: "mille" }, undefined, "pos"],
        [6, 6, " ", "million", "millions"],
        [9, 9, " ", "milliard", "milliards"], [12, 12, " ", "billion", "billions"],
      ],
      curSym: {
        USD: "$US", GBP: "\u00a3GB", JPY: "JPY", CNY: "CNY", CAD: "$CA",
        AUD: "$AU", HKD: "HKD", MXN: "$MX", TWD: "TWD", CLP: "$CL",
      },
    },
    ja: {
      dec: ".", grp: ",", minGrp: 1, minus: "-", nan: "NaN", pct: ["", "%"],
      curPos: "pre", curSpace: "", curNeg: "signPre", acc: true, nameSpace: "",
      approx: "\u7d04", range: ["\uff5e", " \uff5e "], rangeCollapse: "none",
      cS: [[4, 4, "", "\u4e07"], [8, 8, "", "\u5104"], [12, 12, "", "\u5146"]],
      cL: [[4, 4, "", "\u4e07"], [8, 8, "", "\u5104"], [12, 12, "", "\u5146"]],
      curSym: { JPY: "\uffe5", CNY: "\u5143" },
    },
    zh: {
      dec: ".", grp: ",", minGrp: 1, minus: "-", nan: "NaN", pct: ["", "%"],
      curPos: "pre", curSpace: "", curNeg: "signPre", acc: true, nameSpace: "",
      approx: "~", range: ["-", " - "], rangeCollapse: "pre",
      cS: [[4, 4, "", "\u4e07"], [8, 8, "", "\u4ebf"], [12, 12, "", "\u4e07\u4ebf"]],
      cL: [[4, 4, "", "\u4e07"], [8, 8, "", "\u4ebf"], [12, 12, "", "\u4e07\u4ebf"]],
      curSym: { USD: "US$", JPY: "JP\u00a5", CNY: "\u00a5", AUD: "AU$" },
    },
    "zh-TW": {
      dec: ".", grp: ",", minGrp: 1, minus: "-", nan: "\u975e\u6578\u503c", pct: ["", "%"],
      curPos: "pre", curSpace: "", curNeg: "signPre", acc: true, nameSpace: " ",
      approx: "~", range: ["-", " - "], rangeCollapse: "pre",
      cS: [[4, 4, "", "\u842c"], [8, 8, "", "\u5104"], [12, 12, "", "\u5146"]],
      cL: [[4, 4, "", "\u842c"], [8, 8, "", "\u5104"], [12, 12, "", "\u5146"]],
      curSym: { USD: "US$", JPY: "\u00a5", CNY: "CN\u00a5", KRW: "\uffe6", AUD: "AU$" },
    },
    es: {
      dec: ",", grp: ".", minGrp: 2, minus: "-", nan: "NaN", pct: ["", "\u00a0%"],
      curPos: "post", curSpace: "\u00a0", curNeg: "signPre", acc: false, nameSpace: " ",
      approx: "~", range: ["-", " - "], rangeCollapse: "post",
      cS: [[3, 3, "\u00a0", "mil"], [6, 6, "\u00a0", "M"], [12, 12, "\u00a0", "B"]],
      cL: [
        [3, 3, " ", "mil"], [6, 6, " ", "mill\u00f3n", "millones"],
        [9, 9, " ", "mil millones"], [12, 12, " ", "bill\u00f3n", "billones"],
      ],
      curSym: {
        USD: "US$", GBP: "GBP", JPY: "JPY", CNY: "CNY", KRW: "KRW",
        CAD: "CAD", AUD: "AUD", HKD: "HKD", INR: "INR", BRL: "BRL", MXN: "MXN", TWD: "TWD",
      },
    },
    pt: {
      dec: ",", grp: ".", minGrp: 1, minus: "-", nan: "NaN", pct: ["", "%"],
      curPos: "pre", curSpace: "\u00a0", curNeg: "signPre", acc: false, nameSpace: " ",
      approx: "~", range: ["\u2013", " \u2013 "], rangeCollapse: "none",
      cS: [[3, 3, "\u00a0", "mil"], [6, 6, "\u00a0", "mi"], [9, 9, "\u00a0", "bi"], [12, 12, "\u00a0", "tri"]],
      cL: [
        [3, 3, " ", "mil"], [6, 6, " ", "milh\u00e3o", "milh\u00f5es"],
        [9, 9, " ", "bilh\u00e3o", "bilh\u00f5es"], [12, 12, " ", "trilh\u00e3o", "trilh\u00f5es"],
      ],
      curSym: { USD: "US$", JPY: "JP\u00a5", AUD: "AU$" },
    },
    it: {
      dec: ",", grp: ".", minGrp: 2, minus: "-", nan: "NaN", pct: ["", "%"],
      curPos: "post", curSpace: "\u00a0", curNeg: "signPre", acc: false, nameSpace: " ",
      approx: "~", range: ["-", " - "], rangeCollapse: "post",
      cS: [[3, 3, "", "K"], [6, 6, "\u00a0", "Mln"], [9, 9, "\u00a0", "Mld"], [12, 12, "\u00a0", "Bln"]],
      cL: [
        [3, 3, " ", "mille", "mila", true], [6, 6, " ", "milione", "milioni"],
        [9, 9, " ", "miliardo", "miliardi"], [12, 12, " ", "mille miliardi", "mila miliardi"],
      ],
      curSym: {
        USD: "USD", JPY: "JPY", KRW: "KRW", HKD: "HKD", INR: "INR",
        BRL: "BRL", MXN: "MXN", TWD: "TWD", VND: "VND",
      },
    },
    ru: {
      dec: ",", grp: "\u00a0", minGrp: 1, minus: "-", nan: "\u043d\u0435\u00a0\u0447\u0438\u0441\u043b\u043e",
      pct: ["", "\u00a0%"], curPos: "post", curSpace: "\u00a0", curNeg: "signPre", acc: false,
      nameSpace: " ", approx: "\u2248", range: ["\u2013", " \u2013 "], rangeCollapse: "post",
      cS: [
        [3, 3, "\u00a0", "\u0442\u044b\u0441."], [6, 6, "\u00a0", "\u043c\u043b\u043d"],
        [9, 9, "\u00a0", "\u043c\u043b\u0440\u0434"], [12, 12, "\u00a0", "\u0442\u0440\u043b\u043d"],
      ],
      cL: [
        [3, 3, " ", { one: "\u0442\u044b\u0441\u044f\u0447\u0430", few: "\u0442\u044b\u0441\u044f\u0447\u0438", many: "\u0442\u044b\u0441\u044f\u0447", other: "\u0442\u044b\u0441\u044f\u0447\u0438" }],
        [6, 6, " ", { one: "\u043c\u0438\u043b\u043b\u0438\u043e\u043d", few: "\u043c\u0438\u043b\u043b\u0438\u043e\u043d\u0430", many: "\u043c\u0438\u043b\u043b\u0438\u043e\u043d\u043e\u0432", other: "\u043c\u0438\u043b\u043b\u0438\u043e\u043d\u0430" }],
        [9, 9, " ", { one: "\u043c\u0438\u043b\u043b\u0438\u0430\u0440\u0434", few: "\u043c\u0438\u043b\u043b\u0438\u0430\u0440\u0434\u0430", many: "\u043c\u0438\u043b\u043b\u0438\u0430\u0440\u0434\u043e\u0432", other: "\u043c\u0438\u043b\u043b\u0438\u0430\u0440\u0434\u0430" }],
        [12, 12, " ", { one: "\u0442\u0440\u0438\u043b\u043b\u0438\u043e\u043d", few: "\u0442\u0440\u0438\u043b\u043b\u0438\u043e\u043d\u0430", many: "\u0442\u0440\u0438\u043b\u043b\u0438\u043e\u043d\u043e\u0432", other: "\u0442\u0440\u0438\u043b\u043b\u0438\u043e\u043d\u0430" }],
      ],
      curSym: { RUB: "\u20bd" },
    },
    ko: {
      dec: ".", grp: ",", minGrp: 1, minus: "-", nan: "NaN", pct: ["", "%"],
      curPos: "pre", curSpace: "", curNeg: "signPre", acc: true, nameSpace: " ",
      approx: "~", range: ["~", " ~ "], rangeCollapse: "none",
      cS: [[3, 3, "", "\ucc9c"], [4, 4, "", "\ub9cc"], [8, 8, "", "\uc5b5"], [12, 12, "", "\uc870"]],
      cL: [[3, 3, "", "\ucc9c"], [4, 4, "", "\ub9cc"], [8, 8, "", "\uc5b5"], [12, 12, "", "\uc870"]],
      curSym: { USD: "US$", JPY: "JP\u00a5", AUD: "AU$" },
    },
    nl: {
      dec: ",", grp: ".", minGrp: 1, minus: "-", nan: "NaN", pct: ["", "%"],
      curPos: "pre", curSpace: "\u00a0", curNeg: "curSign", acc: true, nameSpace: " ",
      approx: "~", range: ["-", " - "], rangeCollapse: "none",
      cS: [[3, 3, "", "K"], [6, 6, "\u00a0", "mln."], [9, 9, "\u00a0", "mld."], [12, 12, "\u00a0", "bln."]],
      cL: [
        [3, 3, " ", "duizend"], [6, 6, " ", "miljoen"],
        [9, 9, " ", "miljard"], [12, 12, " ", "biljoen"],
      ],
      curSym: { USD: "US$", JPY: "JP\u00a5", AUD: "AU$" },
    },
    sv: {
      dec: ",", grp: "\u00a0", minGrp: 1, minus: "\u2212", nan: "NaN", pct: ["", "\u00a0%"],
      curPos: "post", curSpace: "\u00a0", curNeg: "signPre", acc: false, nameSpace: " ",
      approx: "~", range: ["\u2013", " \u2013 "], rangeCollapse: "post",
      cS: [[3, 3, "\u00a0", "tn"], [6, 6, "\u00a0", "mn"], [9, 9, "\u00a0", "md"], [12, 12, "\u00a0", "bn"]],
      cL: [
        [3, 3, " ", "tusen"], [6, 6, " ", "miljon", "miljoner"],
        [9, 9, " ", "miljard", "miljarder"], [12, 12, " ", "biljon", "biljoner"],
      ],
      curSym: { USD: "US$", GBP: "GBP", JPY: "JPY", CNY: "CNY", KRW: "KRW", VND: "VND" },
    },
    pl: {
      dec: ",", grp: "\u00a0", minGrp: 2, minus: "-", nan: "NaN", pct: ["", "%"],
      curPos: "post", curSpace: "\u00a0", curNeg: "signPre", acc: true, nameSpace: " ",
      approx: "~", range: ["\u2013", " \u2013 "], rangeCollapse: "post",
      cS: [[3, 3, "\u00a0", "tys."], [6, 6, "\u00a0", "mln"], [9, 9, "\u00a0", "mld"], [12, 12, "\u00a0", "bln"]],
      cL: [
        [3, 3, " ", { one: "tysi\u0105c", few: "tysi\u0105ce", many: "tysi\u0119cy", other: "tysi\u0105ca" }],
        [6, 6, " ", { one: "milion", few: "miliony", many: "milion\u00f3w", other: "miliona" }],
        [9, 9, " ", { one: "miliard", few: "miliardy", many: "miliard\u00f3w", other: "miliarda" }],
        [12, 12, " ", { one: "bilion", few: "biliony", many: "bilion\u00f3w", other: "biliona" }],
      ],
      curSym: { USD: "USD", GBP: "GBP", JPY: "JPY", CNY: "CNY", KRW: "KRW", VND: "VND", PLN: "z\u0142" },
    },
    tr: {
      dec: ",", grp: ".", minGrp: 1, minus: "-", nan: "NaN", pct: ["%", ""],
      curPos: "pre", curSpace: "", curNeg: "signPre", acc: false, nameSpace: " ", nameWithSym: true,
      approx: "~", range: ["-", " - "], rangeCollapse: "none",
      cS: [[3, 3, "\u00a0", "B"], [6, 6, "\u00a0", "Mn"], [9, 9, "\u00a0", "Mr"], [12, 12, "\u00a0", "Tn"]],
      cL: [
        [3, 3, " ", "bin"], [6, 6, " ", "milyon"],
        [9, 9, " ", "milyar"], [12, 12, " ", "trilyon"],
      ],
      curSym: { TRY: "\u20ba" },
    },
  };
  NUMBER_LOCALES["zh-Hant"] = NUMBER_LOCALES["zh-TW"];
  NUMBER_LOCALES["zh-HK"] = NUMBER_LOCALES["zh-TW"];

  // English unit table for all 45 ECMA-402 sanctioned units:
  // [longOne, longOther, shortOne, shortOther, narrow, shortSep?, narrowSep?]
  const EN_UNITS = {
    acre: ["acre", "acres", "ac", "ac", "ac"],
    bit: ["bit", "bits", "bit", "bit", "bit"],
    byte: ["byte", "bytes", "byte", "byte", "B"],
    celsius: ["degree Celsius", "degrees Celsius", "\u00b0C", "\u00b0C", "\u00b0C", ""],
    centimeter: ["centimeter", "centimeters", "cm", "cm", "cm"],
    day: ["day", "days", "day", "days", "d"],
    degree: ["degree", "degrees", "deg", "deg", "\u00b0"],
    fahrenheit: ["degree Fahrenheit", "degrees Fahrenheit", "\u00b0F", "\u00b0F", "\u00b0", ""],
    "fluid-ounce": ["fluid ounce", "fluid ounces", "fl oz", "fl oz", "fl oz"],
    foot: ["foot", "feet", "ft", "ft", "\u2032"],
    gallon: ["gallon", "gallons", "gal", "gal", "gal"],
    gigabit: ["gigabit", "gigabits", "Gb", "Gb", "Gb"],
    gigabyte: ["gigabyte", "gigabytes", "GB", "GB", "GB"],
    gram: ["gram", "grams", "g", "g", "g"],
    hectare: ["hectare", "hectares", "ha", "ha", "ha"],
    hour: ["hour", "hours", "hr", "hr", "h"],
    inch: ["inch", "inches", "in", "in", "\u2033"],
    kilobit: ["kilobit", "kilobits", "kb", "kb", "kb"],
    kilobyte: ["kilobyte", "kilobytes", "kB", "kB", "kB"],
    kilogram: ["kilogram", "kilograms", "kg", "kg", "kg"],
    kilometer: ["kilometer", "kilometers", "km", "km", "km"],
    liter: ["liter", "liters", "L", "L", "L"],
    megabit: ["megabit", "megabits", "Mb", "Mb", "Mb"],
    megabyte: ["megabyte", "megabytes", "MB", "MB", "MB"],
    meter: ["meter", "meters", "m", "m", "m"],
    microsecond: ["microsecond", "microseconds", "\u03bcs", "\u03bcs", "\u03bcs"],
    mile: ["mile", "miles", "mi", "mi", "mi"],
    "mile-scandinavian": ["mile-scandinavian", "miles-scandinavian", "smi", "smi", "smi"],
    milliliter: ["milliliter", "milliliters", "mL", "mL", "mL"],
    millimeter: ["millimeter", "millimeters", "mm", "mm", "mm"],
    millisecond: ["millisecond", "milliseconds", "ms", "ms", "ms"],
    minute: ["minute", "minutes", "min", "min", "m"],
    month: ["month", "months", "mth", "mths", "m"],
    nanosecond: ["nanosecond", "nanoseconds", "ns", "ns", "ns"],
    ounce: ["ounce", "ounces", "oz", "oz", "oz"],
    percent: ["percent", "percent", "%", "%", "%", ""],
    petabyte: ["petabyte", "petabytes", "PB", "PB", "PB"],
    pound: ["pound", "pounds", "lb", "lb", "#"],
    second: ["second", "seconds", "sec", "sec", "s"],
    stone: ["stone", "stones", "st", "st", "st"],
    terabit: ["terabit", "terabits", "Tb", "Tb", "Tb"],
    terabyte: ["terabyte", "terabytes", "TB", "TB", "TB"],
    week: ["week", "weeks", "wk", "wks", "w"],
    yard: ["yard", "yards", "yd", "yd", "yd"],
    year: ["year", "years", "yr", "yrs", "y"],
  };

  // Localized common units for de, fr, ja, zh, es:
  // { long: [one, other], short: [sep, label], narrow: [sep, label] } (optional pre for ja celsius/fahrenheit).
  const LOCALE_UNITS = {
    de: {
      byte: { l: ["\u00a0Byte", " Byte"], s: [" ", "Byte"], n: [" ", "B"] },
      kilobyte: { l: ["\u00a0Kilobyte", " Kilobyte"], s: [" ", "kB"], n: [" ", "kB"] },
      megabyte: { l: ["\u00a0Megabyte", " Megabyte"], s: [" ", "MB"], n: [" ", "MB"] },
      gigabyte: { l: ["\u00a0Gigabyte", " Gigabyte"], s: ["\u00a0", "GB"], n: ["\u00a0", "GB"] },
      second: { l: [" Sekunde", " Sekunden"], s: [" ", "Sek."], n: [" ", "Sek."] },
      millisecond: { l: [" Millisekunde", " Millisekunden"], s: [" ", "ms"], n: [" ", "ms"] },
      minute: { l: [" Minute", " Minuten"], s: [" ", "Min."], n: [" ", "Min."] },
      hour: { l: [" Stunde", " Stunden"], s: [" ", "Std."], n: ["", "h"] },
      day: { l: [" Tag", " Tage"], s: [" ", "Tg."], n: [" ", "T"] },
      meter: { l: [" Meter", " Meter"], s: [" ", "m"], n: [" ", "m"] },
      kilometer: { l: [" Kilometer", " Kilometer"], s: [" ", "km"], n: [" ", "km"] },
      centimeter: { l: [" Zentimeter", " Zentimeter"], s: [" ", "cm"], n: [" ", "cm"] },
      gram: { l: [" Gramm", " Gramm"], s: [" ", "g"], n: [" ", "g"] },
      kilogram: { l: [" Kilogramm", " Kilogramm"], s: [" ", "kg"], n: [" ", "kg"] },
      celsius: { l: [" Grad Celsius", " Grad Celsius"], s: [" ", "\u00b0C"], n: [" ", "\u00b0C"] },
      fahrenheit: { l: [" Grad Fahrenheit", " Grad Fahrenheit"], s: [" ", "\u00b0F"], n: ["", "\u00b0F"] },
      percent: { l: [" Prozent", " Prozent"], s: ["\u00a0", "%"], n: ["\u00a0", "%"] },
    },
    fr: {
      byte: { l: ["\u00a0octet", "\u00a0octets"], s: ["\u202f", "o"], n: ["", "o"] },
      kilobyte: { l: ["\u00a0kilooctet", "\u00a0kilooctets"], s: ["\u202f", "ko"], n: ["", "ko"] },
      megabyte: { l: ["\u00a0m\u00e9gaoctet", "\u00a0m\u00e9gaoctets"], s: ["\u202f", "Mo"], n: ["", "Mo"] },
      gigabyte: { l: ["\u00a0gigaoctet", "\u00a0gigaoctets"], s: ["\u202f", "Go"], n: ["", "Go"] },
      second: { l: ["\u00a0seconde", "\u00a0secondes"], s: ["\u202f", "s"], n: ["", "s"] },
      millisecond: { l: ["\u00a0milliseconde", "\u00a0millisecondes"], s: ["\u202f", "ms"], n: ["", "ms"] },
      minute: { l: [" minute", " minutes"], s: ["\u00a0", "min"], n: ["", "min"] },
      hour: { l: ["\u00a0heure", "\u00a0heures"], s: ["\u202f", "h"], n: ["", "h"] },
      day: { l: ["\u00a0jour", "\u00a0jours"], s: ["\u202f", "j"], n: ["", "j"] },
      meter: { l: ["\u00a0m\u00e8tre", "\u00a0m\u00e8tres"], s: ["\u202f", "m"], n: ["", "m"] },
      kilometer: { l: ["\u00a0kilom\u00e8tre", "\u00a0kilom\u00e8tres"], s: ["\u202f", "km"], n: ["", "km"] },
      centimeter: { l: ["\u00a0centim\u00e8tre", "\u00a0centim\u00e8tres"], s: ["\u202f", "cm"], n: ["", "cm"] },
      gram: { l: ["\u00a0gramme", "\u00a0grammes"], s: ["\u202f", "g"], n: ["", "g"] },
      kilogram: { l: ["\u00a0kilogramme", "\u00a0kilogrammes"], s: ["\u202f", "kg"], n: ["", "kg"] },
      celsius: { l: ["\u00a0degr\u00e9 Celsius", "\u00a0degr\u00e9s Celsius"], s: ["\u202f", "\u00b0C"], n: ["", "\u00b0C"] },
      fahrenheit: { l: ["\u00a0degr\u00e9 Fahrenheit", "\u00a0degr\u00e9s Fahrenheit"], s: ["\u202f", "\u00b0F"], n: ["", "\u00b0F"] },
      percent: { l: [" pour cent", " pour cent"], s: ["\u00a0", "%"], n: ["\u00a0", "%"] },
    },
    ja: {
      byte: { l: [" \u30d0\u30a4\u30c8", " \u30d0\u30a4\u30c8"], s: [" ", "byte"], n: ["", "B"] },
      kilobyte: { l: [" \u30ad\u30ed\u30d0\u30a4\u30c8", " \u30ad\u30ed\u30d0\u30a4\u30c8"], s: [" ", "KB"], n: ["", "KB"] },
      megabyte: { l: [" \u30e1\u30ac\u30d0\u30a4\u30c8", " \u30e1\u30ac\u30d0\u30a4\u30c8"], s: [" ", "MB"], n: ["", "MB"] },
      gigabyte: { l: [" \u30ae\u30ac\u30d0\u30a4\u30c8", " \u30ae\u30ac\u30d0\u30a4\u30c8"], s: [" ", "GB"], n: ["", "GB"] },
      second: { l: [" \u79d2", " \u79d2"], s: [" ", "\u79d2"], n: ["", "s"] },
      millisecond: { l: [" \u30df\u30ea\u79d2", " \u30df\u30ea\u79d2"], s: [" ", "ms"], n: ["", "ms"] },
      minute: { l: [" \u5206", " \u5206"], s: [" ", "\u5206"], n: ["", "m"] },
      hour: { l: [" \u6642\u9593", " \u6642\u9593"], s: [" ", "\u6642\u9593"], n: ["", "h"] },
      day: { l: [" \u65e5", " \u65e5"], s: [" ", "\u65e5"], n: ["", "d"] },
      meter: { l: [" \u30e1\u30fc\u30c8\u30eb", " \u30e1\u30fc\u30c8\u30eb"], s: [" ", "m"], n: ["", "m"] },
      kilometer: { l: [" \u30ad\u30ed\u30e1\u30fc\u30c8\u30eb", " \u30ad\u30ed\u30e1\u30fc\u30c8\u30eb"], s: [" ", "km"], n: ["", "km"] },
      centimeter: { l: [" \u30bb\u30f3\u30c1\u30e1\u30fc\u30c8\u30eb", " \u30bb\u30f3\u30c1\u30e1\u30fc\u30c8\u30eb"], s: [" ", "cm"], n: ["", "cm"] },
      gram: { l: [" \u30b0\u30e9\u30e0", " \u30b0\u30e9\u30e0"], s: [" ", "g"], n: ["", "g"] },
      kilogram: { l: [" \u30ad\u30ed\u30b0\u30e9\u30e0", " \u30ad\u30ed\u30b0\u30e9\u30e0"], s: [" ", "kg"], n: ["", "kg"] },
      celsius: { lPre: "\u6442\u6c0f ", l: [" \u5ea6", " \u5ea6"], s: ["", "\u00b0C"], n: ["", "\u00b0C"] },
      fahrenheit: { lPre: "\u83ef\u6c0f ", l: [" \u5ea6", " \u5ea6"], s: ["", "\u00b0F"], n: ["", "\u00b0F"] },
      percent: { l: [" \u30d1\u30fc\u30bb\u30f3\u30c8", " \u30d1\u30fc\u30bb\u30f3\u30c8"], s: ["", "%"], n: ["", "%"] },
    },
    zh: {
      byte: { l: ["\u5b57\u8282", "\u5b57\u8282"], s: [" ", "B"], n: [" ", "B"] },
      kilobyte: { l: ["\u5343\u5b57\u8282", "\u5343\u5b57\u8282"], s: [" ", "kB"], n: [" ", "kB"] },
      megabyte: { l: ["\u5146\u5b57\u8282", "\u5146\u5b57\u8282"], s: [" ", "MB"], n: [" ", "MB"] },
      gigabyte: { l: ["\u5409\u5b57\u8282", "\u5409\u5b57\u8282"], s: [" ", "GB"], n: [" ", "GB"] },
      second: { l: ["\u79d2\u949f", "\u79d2\u949f"], s: ["", "\u79d2"], n: ["", "\u79d2"] },
      millisecond: { l: ["\u6beb\u79d2", "\u6beb\u79d2"], s: ["", "\u6beb\u79d2"], n: ["", "ms"] },
      minute: { l: ["\u5206\u949f", "\u5206\u949f"], s: ["", "\u5206\u949f"], n: ["", "\u5206\u949f"] },
      hour: { l: ["\u5c0f\u65f6", "\u5c0f\u65f6"], s: ["", "\u5c0f\u65f6"], n: ["", "\u5c0f\u65f6"] },
      day: { l: ["\u5929", "\u5929"], s: ["", "\u5929"], n: ["", "\u5929"] },
      meter: { l: ["\u7c73", "\u7c73"], s: ["", "\u7c73"], n: ["", "\u7c73"] },
      kilometer: { l: ["\u516c\u91cc", "\u516c\u91cc"], s: ["", "\u516c\u91cc"], n: ["", "\u516c\u91cc"] },
      centimeter: { l: ["\u5398\u7c73", "\u5398\u7c73"], s: ["", "\u5398\u7c73"], n: ["", "\u5398\u7c73"] },
      gram: { l: ["\u514b", "\u514b"], s: [" ", "g"], n: ["", "g"] },
      kilogram: { l: ["\u5343\u514b", "\u5343\u514b"], s: [" ", "kg"], n: ["", "kg"] },
      celsius: { l: ["\u6444\u6c0f\u5ea6", "\u6444\u6c0f\u5ea6"], s: ["", "\u00b0C"], n: ["", "\u00b0C"] },
      fahrenheit: { l: ["\u534e\u6c0f\u5ea6", "\u534e\u6c0f\u5ea6"], s: ["", "\u00b0F"], n: ["", "\u00b0F"] },
      percent: { l: ["%", "%"], s: ["", "%"], n: ["", "%"] },
    },
    es: {
      byte: { l: [" byte", " bytes"], s: [" ", "B"], n: ["", "B"] },
      kilobyte: { l: [" kilobyte", " kilobytes"], s: [" ", "kB"], n: ["", "kB"] },
      megabyte: { l: [" megabyte", " megabytes"], s: [" ", "MB"], n: ["", "MB"] },
      gigabyte: { l: [" gigabyte", " gigabytes"], s: [" ", "GB"], n: ["", "GB"] },
      second: { l: [" segundo", " segundos"], s: [" ", "s"], n: ["", "s"] },
      millisecond: { l: [" milisegundo", " milisegundos"], s: [" ", "ms"], n: ["", "ms"] },
      minute: { l: [" minuto", " minutos"], s: [" ", "min"], n: ["", "min"] },
      hour: { l: [" hora", " horas"], s: [" ", "h"], n: ["", "h"] },
      day: { l: [" d\u00eda", " d\u00edas"], s: [" ", "d"], n: ["", "d"] },
      meter: { l: [" metro", " metros"], s: [" ", "m"], n: ["", "m"] },
      kilometer: { l: [" kil\u00f3metro", " kil\u00f3metros"], s: [" ", "km"], n: ["", "km"] },
      centimeter: { l: [" cent\u00edmetro", " cent\u00edmetros"], s: [" ", "cm"], n: ["", "cm"] },
      gram: { l: [" gramo", " gramos"], s: [" ", "g"], n: ["", "g"] },
      kilogram: { l: [" kilogramo", " kilogramos"], s: [" ", "kg"], n: ["", "kg"] },
      celsius: { l: [" grado Celsius", " grados Celsius"], s: [" ", "\u00b0C"], n: ["", "\u00b0C"] },
      fahrenheit: { l: [" grado Fahrenheit", " grados Fahrenheit"], s: [" ", "\u00b0F"], n: ["", "\u00b0F"] },
      percent: { l: [" por ciento", " por ciento"], s: ["\u00a0", "%"], n: ["\u00a0", "%"] },
    },
  };

  const resolveUnitAffix = (locale, unit, unitDisplay, pluralCat) => {
    const { lang } = localeParts(locale);
    const locUnits = LOCALE_UNITS[lang];
    const perIdx = unit.indexOf("-per-");
    if (perIdx !== -1) {
      const numUnit = unit.slice(0, perIdx);
      const denUnit = unit.slice(perIdx + 5);
      const numEn = EN_UNITS[numUnit];
      const denEn = EN_UNITS[denUnit];
      if (numEn && denEn) {
        if (unitDisplay === "long") {
          const numText = pluralCat === "one" ? numEn[0] : numEn[1];
          return { pre: "", sep: " ", label: `${numText} per ${denEn[0]}` };
        }
        if (unit === "mile-per-hour") {
          return { pre: "", sep: unitDisplay === "narrow" ? "" : " ", label: "mph" };
        }
        const denShort = denUnit === "hour" ? "h" : denUnit === "second" ? "s" : denEn[2];
        const numText = unitDisplay === "narrow" ? numEn[4] : numEn[2];
        const denText = unitDisplay === "narrow" ? denEn[4] : denShort;
        return {
          pre: "",
          sep: unitDisplay === "narrow" ? "" : " ",
          label: `${numText}/${denText}`,
        };
      }
    }
    if (locUnits && locUnits[unit] !== undefined) {
      const entry = locUnits[unit];
      if (unitDisplay === "long") {
        const raw = pluralCat === "one" ? entry.l[0] : entry.l[1];
        const pre = entry.lPre ?? "";
        const leadSpace = raw.startsWith(" ") || raw.startsWith("\u00a0") || raw.startsWith("\u202f");
        return {
          pre,
          sep: leadSpace ? raw[0] : "",
          label: leadSpace ? raw.slice(1) : raw,
        };
      }
      const pair = unitDisplay === "narrow" ? entry.n : entry.s;
      return { pre: "", sep: pair[0], label: pair[1] };
    }
    const en = EN_UNITS[unit];
    if (en === undefined) return { pre: "", sep: " ", label: unit };
    if (unitDisplay === "long") {
      return { pre: "", sep: " ", label: pluralCat === "one" ? en[0] : en[1] };
    }
    if (unitDisplay === "short") {
      const sep = en[5] !== undefined ? en[5] : " ";
      return { pre: "", sep, label: pluralCat === "one" ? en[2] : en[3] };
    }
    return { pre: "", sep: "", label: en[4] };
  };

  const resolveCurrencyText = (locale, locData, currency, currencyDisplay, pluralCat) => {
    if (currencyDisplay === "code") return currency;
    if (currencyDisplay === "narrowSymbol") {
      return NARROW_CURRENCY_SYMBOLS[currency] ?? BASE_CURRENCY_SYMBOLS[currency] ?? currency;
    }
    if (currencyDisplay === "name") {
      const locNames = lookupLocaleTable(LOCALE_CURRENCY_NAMES, locale, "");
      if (locNames !== undefined && locNames[currency] !== undefined) {
        const entry = locNames[currency];
        if (typeof entry === "string") return entry;
        if (Array.isArray(entry)) return pluralCat === "one" ? entry[0] : entry[1];
        return entry[pluralCat] ?? entry.other;
      }
      return formatEnglishCurrencyName(currency, pluralCat);
    }
    return locData.curSym[currency] ?? BASE_CURRENCY_SYMBOLS[currency] ?? currency;
  };

  const needsCurrencyLetterSpace = (text) => /[A-Za-z\u4e00-\u9fff]$/.test(text);

  const selectCompactTier = (tiers, mag) => {
    let chosen = null;
    for (let i = 0; i < tiers.length; i += 1) {
      if (mag >= tiers[i][0]) chosen = tiers[i];
      else break;
    }
    return chosen;
  };

  const groupIntegerParts = (intDigits, locData, useGrouping) => {
    const len = intDigits.length;
    const minDigits = useGrouping === false
      ? Infinity
      : useGrouping === "always"
      ? 4
      : useGrouping === "min2"
      ? 5
      : locData.minGrp === 2 ? 5 : 4;
    if (len < minDigits) {
      return [{ type: "integer", value: intDigits }];
    }
    const parts = [];
    const first = len % 3 || 3;
    parts.push({ type: "integer", value: intDigits.slice(0, first) });
    for (let i = first; i < len; i += 3) {
      parts.push({ type: "group", value: locData.grp });
      parts.push({ type: "integer", value: intDigits.slice(i, i + 3) });
    }
    return parts;
  };

  const formatNumberPartsInternal = (nf, dec) => {
    const locData = nf._locData;
    const style = nf._style;
    const notation = nf._notation;
    const signDisplay = nf._signDisplay;
    const lang = localeParts(nf._locale).lang;

    const resolveSignKind = (negative, isZero, isNan) => {
      if (signDisplay === "never") return 0;
      if (isNan) return signDisplay === "always" ? 1 : 0;
      if (signDisplay === "always") return negative ? -1 : 1;
      if (signDisplay === "exceptZero") return isZero ? 0 : (negative ? -1 : 1);
      if (signDisplay === "negative") return (negative && !isZero) ? -1 : 0;
      // "auto"
      return negative ? -1 : 0;
    };

    let coreParts;
    let signKind;
    let pluralCat = "other";
    let compactTier = null;
    let compactOmitNumber = false;

    if (dec.kind === "nan") {
      signKind = resolveSignKind(false, false, true);
      coreParts = [{ type: "nan", value: locData.nan }];
    } else if (dec.kind === "infinity") {
      signKind = resolveSignKind(dec.negative, false, false);
      coreParts = [{ type: "infinity", value: "\u221e" }];
    } else {
      let scaled = dec;
      if (style === "percent" && dec.digits !== "0") {
        scaled = { kind: "finite", negative: dec.negative, digits: dec.digits, mag: dec.mag + 2 };
      }

      let formatted;
      let exponent;

      if (notation === "scientific" || notation === "engineering") {
        if (scaled.digits === "0") {
          exponent = 0;
          formatted = formatNumericToString(nf._digits, scaled);
        } else {
          exponent = notation === "engineering"
            ? Math.floor(scaled.mag / 3) * 3
            : scaled.mag;
          let mantissa = {
            kind: "finite",
            negative: scaled.negative,
            digits: scaled.digits,
            mag: scaled.mag - exponent,
          };
          formatted = formatNumericToString(nf._digits, mantissa);
          const carryLimit = notation === "engineering" ? 3 : 1;
          if (!formatted.isZero && formatted.mag >= carryLimit) {
            const shift = notation === "engineering" ? 3 : 1;
            exponent += shift;
            mantissa = {
              kind: "finite",
              negative: scaled.negative,
              digits: scaled.digits,
              mag: scaled.mag - exponent,
            };
            formatted = formatNumericToString(nf._digits, mantissa);
          }
        }
        signKind = resolveSignKind(scaled.negative, formatted.isZero, false);
        coreParts = [{ type: "integer", value: formatted.intDigits }];
        if (formatted.fracDigits.length > 0) {
          coreParts.push({ type: "decimal", value: locData.dec });
          coreParts.push({ type: "fraction", value: formatted.fracDigits });
        }
        coreParts.push({ type: "exponentSeparator", value: "E" });
        if (exponent < 0) {
          coreParts.push({ type: "exponentMinusSign", value: locData.minus });
        }
        coreParts.push({ type: "exponentInteger", value: String(Math.abs(exponent)) });
        pluralCat = selectPluralCategory(lang, "cardinal", formatted.intDigits, formatted.fracDigits, 0);
      } else if (notation === "compact") {
        const tiers = nf._compactDisplay === "long" ? locData.cL : locData.cS;
        if (scaled.digits === "0") {
          formatted = formatNumericToString(nf._digits, scaled);
        } else {
          compactTier = selectCompactTier(tiers, scaled.mag);
          let divExp = compactTier ? compactTier[1] : 0;
          let shifted = {
            kind: "finite",
            negative: scaled.negative,
            digits: scaled.digits,
            mag: scaled.mag - divExp,
          };
          formatted = formatNumericToString(nf._digits, shifted);
          // Re-evaluate compact tier if rounding carried into a higher tier (e.g. 999.9 -> 1K).
          if (!formatted.isZero) {
            const roundedMag = formatted.mag + divExp;
            const nextTier = selectCompactTier(tiers, roundedMag);
            if (nextTier !== compactTier) {
              compactTier = nextTier;
              divExp = compactTier ? compactTier[1] : 0;
              shifted = {
                kind: "finite",
                negative: scaled.negative,
                digits: scaled.digits,
                mag: scaled.mag - divExp,
              };
              formatted = formatNumericToString(nf._digits, shifted);
            }
          }
        }
        signKind = resolveSignKind(scaled.negative, formatted.isZero, false);
        pluralCat = selectPluralCategory(
          lang,
          "cardinal",
          formatted.intDigits,
          formatted.fracDigits,
          0,
        );
        if (compactTier && compactTier[5] && formatted.intDigits === "1" &&
            formatted.fracDigits === "" && (compactTier[5] === true || !scaled.negative)) {
          compactOmitNumber = true;
          coreParts = [];
        } else {
          coreParts = groupIntegerParts(formatted.intDigits, locData, nf._useGrouping);
          if (formatted.fracDigits.length > 0) {
            coreParts.push({ type: "decimal", value: locData.dec });
            coreParts.push({ type: "fraction", value: formatted.fracDigits });
          }
        }
        if (compactTier) {
          const spec = compactTier[3];
          let label;
          if (typeof spec === "object") {
            label = compactOmitNumber && spec.exact1 !== undefined
              ? spec.exact1
              : (spec[pluralCat] ?? spec.other);
          } else {
            label = compactTier[4] !== undefined && pluralCat !== "one"
              ? compactTier[4]
              : spec;
          }
          if (!compactOmitNumber && compactTier[2] !== "") {
            coreParts.push({ type: "literal", value: compactTier[2] });
          }
          coreParts.push({ type: "compact", value: label });
        }
      } else {
        formatted = formatNumericToString(nf._digits, scaled);
        signKind = resolveSignKind(scaled.negative, formatted.isZero, false);
        coreParts = groupIntegerParts(formatted.intDigits, locData, nf._useGrouping);
        if (formatted.fracDigits.length > 0) {
          coreParts.push({ type: "decimal", value: locData.dec });
          coreParts.push({ type: "fraction", value: formatted.fracDigits });
        }
        pluralCat = selectPluralCategory(lang, "cardinal", formatted.intDigits, formatted.fracDigits, 0);
      }
    }

    const signPart = signKind < 0
      ? { type: "minusSign", value: locData.minus }
      : signKind > 0
      ? { type: "plusSign", value: "+" }
      : null;

    if (style === "decimal") {
      return signPart ? [signPart, ...coreParts] : coreParts;
    }

    if (style === "percent") {
      const [pctPre, pctPost] = locData.pct;
      const out = [];
      if (signPart) out.push(signPart);
      if (pctPre !== "") out.push({ type: "percentSign", value: pctPre });
      out.push(...coreParts);
      if (pctPost !== "") {
        if (pctPost.length > 1) {
          out.push({ type: "literal", value: pctPost.slice(0, -1) });
          out.push({ type: "percentSign", value: pctPost.slice(-1) });
        } else {
          out.push({ type: "percentSign", value: pctPost });
        }
      }
      return out;
    }

    if (style === "unit") {
      const { pre, sep, label } = resolveUnitAffix(
        nf._locale,
        nf._unit,
        nf._unitDisplay,
        pluralCat,
      );
      const out = [];
      if (pre !== "") {
        out.push({ type: "unit", value: pre.trimEnd() });
        if (pre.endsWith(" ")) out.push({ type: "literal", value: " " });
      }
      if (signPart) out.push(signPart);
      out.push(...coreParts);
      if (sep !== "") out.push({ type: "literal", value: sep });
      out.push({ type: "unit", value: label });
      return out;
    }

    // style === "currency"
    const curText = resolveCurrencyText(
      nf._locale,
      locData,
      nf._currency,
      nf._currencyDisplay,
      pluralCat,
    );
    const curPart = { type: "currency", value: curText };

    if (nf._currencyDisplay === "name") {
      const out = [];
      if (signPart) out.push(signPart);
      if (locData.nameWithSym) {
        const symText = resolveCurrencyText(nf._locale, locData, nf._currency, "symbol", pluralCat);
        out.push({ type: "currency", value: symText });
        if (needsCurrencyLetterSpace(symText)) out.push({ type: "literal", value: "\u00a0" });
      }
      out.push(...coreParts);
      if (locData.nameSpace !== "") out.push({ type: "literal", value: locData.nameSpace });
      out.push(curPart);
      return out;
    }

    const useAccounting = signKind < 0 && nf._currencySign === "accounting" && locData.acc;
    const prefixSpace = locData.curSpace !== ""
      ? locData.curSpace
      : (needsCurrencyLetterSpace(curText) ? "\u00a0" : "");

    if (locData.curPos === "post") {
      const out = [];
      if (useAccounting) out.push({ type: "literal", value: "(" });
      else if (signPart) out.push(signPart);
      out.push(...coreParts);
      if (locData.curSpace !== "") out.push({ type: "literal", value: locData.curSpace });
      out.push(curPart);
      if (useAccounting) out.push({ type: "literal", value: ")" });
      return out;
    }

    // Prefix currency
    const out = [];
    if (useAccounting) {
      out.push({ type: "literal", value: "(" });
      out.push(curPart);
      if (prefixSpace !== "") out.push({ type: "literal", value: prefixSpace });
      out.push(...coreParts);
      out.push({ type: "literal", value: ")" });
    } else if (locData.curNeg === "curSign") {
      out.push(curPart);
      if (prefixSpace !== "") out.push({ type: "literal", value: prefixSpace });
      if (signPart) out.push(signPart);
      out.push(...coreParts);
    } else {
      if (signPart) out.push(signPart);
      out.push(curPart);
      if (prefixSpace !== "") out.push({ type: "literal", value: prefixSpace });
      out.push(...coreParts);
    }
    return out;
  };

  const isNumericPartType = (type) =>
    type === "integer" || type === "group" || type === "decimal" || type === "fraction";

  const formatNumberRangeParts = (nf, start, end) => {
    if (start === undefined) throw new TypeError("Invalid start : undefined");
    if (end === undefined) throw new TypeError("Invalid end : undefined");
    const sDec = toIntlMathValue(start);
    if (sDec.kind === "nan") throw new RangeError("Invalid start : NaN");
    const eDec = toIntlMathValue(end);
    if (eDec.kind === "nan") throw new RangeError("Invalid end : NaN");

    const startParts = formatNumberPartsInternal(nf, sDec);
    const endParts = formatNumberPartsInternal(nf, eDec);
    const locData = nf._locData;

    if (sameParts(startParts, endParts)) {
      return [
        { type: "approximatelySign", value: locData.approx, source: "shared" },
        ...startParts.map((part) => ({ type: part.type, value: part.value, source: "shared" })),
      ];
    }

    let sSlice = startParts;
    let eSlice = endParts;
    let sharedPrefix = [];
    let sharedSuffix = [];

    if (locData.rangeCollapse === "post" && (nf._style === "currency" || nf._style === "percent" || nf._style === "unit")) {
      let tail = 0;
      while (tail < sSlice.length && tail < eSlice.length) {
        const sp = sSlice[sSlice.length - 1 - tail];
        const ep = eSlice[eSlice.length - 1 - tail];
        if (sp.type === ep.type && sp.value === ep.value && !isNumericPartType(sp.type) &&
            sp.type !== "minusSign" && sp.type !== "plusSign" && sp.type !== "infinity") {
          tail += 1;
        } else {
          break;
        }
      }
      if (tail > 0) {
        sharedSuffix = sSlice.slice(sSlice.length - tail);
        sSlice = sSlice.slice(0, sSlice.length - tail);
        eSlice = eSlice.slice(0, eSlice.length - tail);
      }
    } else if (locData.rangeCollapse === "pre" && nf._style === "currency" &&
        nf._currencyDisplay !== "name") {
      let head = 0;
      while (head < sSlice.length && head < eSlice.length) {
        const sp = sSlice[head];
        const ep = eSlice[head];
        if (sp.type === ep.type && sp.value === ep.value &&
            (sp.type === "currency" || sp.type === "literal")) {
          head += 1;
        } else {
          break;
        }
      }
      if (head > 0) {
        sharedPrefix = sSlice.slice(0, head);
        sSlice = sSlice.slice(head);
        eSlice = eSlice.slice(head);
      }
    }

    const pureNumeric = (parts) =>
      parts.length > 0 &&
      isNumericPartType(parts[0].type) &&
      isNumericPartType(parts[parts.length - 1].type);
    const sep = pureNumeric(sSlice) && pureNumeric(eSlice) ? locData.range[0] : locData.range[1];

    const out = [];
    for (const part of sharedPrefix) appendTagged(out, part.type, part.value, "shared");
    for (const part of sSlice) appendTagged(out, part.type, part.value, "startRange");
    appendTagged(out, "literal", sep, "shared");
    for (const part of eSlice) appendTagged(out, part.type, part.value, "endRange");
    for (const part of sharedSuffix) appendTagged(out, part.type, part.value, "shared");
    return out;
  };

  install("NumberFormat", class NumberFormat {
    #format;

    constructor(locales, options) {
      const locale = resolveIntlLocale(locales);
      const source = coerceOptions(options);
      readEnumOption(
        source,
        "localeMatcher",
        ["lookup", "best fit"],
        "best fit",
        "Intl.NumberFormat",
      );
      let numberingSystem = resolveNumberingSystemOption(locales, source);
      const style = readEnumOption(
        source,
        "style",
        ["decimal", "percent", "currency", "unit"],
        "decimal",
        "Intl.NumberFormat",
      );

      let currency;
      if (source.currency !== undefined) {
        const text = toStringValue(source.currency);
        if (!/^[A-Za-z]{3}$/.test(text)) {
          throw new RangeError(`Invalid currency code : ${text}`);
        }
        currency = text.toUpperCase();
      }
      if (style === "currency" && currency === undefined) {
        throw new TypeError("Currency code is required with currency style.");
      }
      const currencyDisplay = readEnumOption(
        source,
        "currencyDisplay",
        ["code", "symbol", "narrowSymbol", "name"],
        "symbol",
        "Intl.NumberFormat",
      );
      const currencySign = readEnumOption(
        source,
        "currencySign",
        ["standard", "accounting"],
        "standard",
        "Intl.NumberFormat",
      );

      let unit;
      if (source.unit !== undefined) {
        const text = toStringValue(source.unit);
        if (!isWellFormedUnitIdentifier(text)) {
          throw new RangeError(`Invalid unit argument for Intl.NumberFormat() '${text}'`);
        }
        if (style === "unit") unit = text;
      } else if (style === "unit") {
        throw new TypeError("Invalid unit argument for Intl.NumberFormat() ''");
      }
      const unitDisplay = readEnumOption(
        source,
        "unitDisplay",
        ["short", "long", "narrow"],
        "short",
        "Intl.NumberFormat",
      );

      const notation = readEnumOption(
        source,
        "notation",
        ["standard", "scientific", "engineering", "compact"],
        "standard",
        "Intl.NumberFormat",
      );

      let mnfdDefault;
      let mxfdDefault;
      if (style === "currency" && notation === "standard") {
        const cDigits = currencyMinorDigits(currency);
        mnfdDefault = cDigits;
        mxfdDefault = cDigits;
      } else if (style === "percent") {
        mnfdDefault = 0;
        mxfdDefault = 0;
      } else {
        mnfdDefault = 0;
        mxfdDefault = 3;
      }
      const digits = resolveDigitOptions(
        source,
        mnfdDefault,
        mxfdDefault,
        notation,
        "Intl.NumberFormat",
      );

      const compactDisplay = readEnumOption(
        source,
        "compactDisplay",
        ["short", "long"],
        "short",
        "Intl.NumberFormat",
      );

      const defaultUseGrouping = notation === "compact" ? "min2" : "auto";
      const rawUseGrouping = source.useGrouping;
      let useGrouping;
      if (rawUseGrouping === undefined) {
        useGrouping = defaultUseGrouping;
      } else if (rawUseGrouping === true) {
        useGrouping = "always";
      } else if (!rawUseGrouping) {
        useGrouping = false;
      } else {
        const text = toStringValue(rawUseGrouping);
        if (text === "true" || text === "false") {
          useGrouping = defaultUseGrouping;
        } else if (text === "auto" || text === "always" || text === "min2") {
          useGrouping = text;
        } else {
          throw new RangeError(
            `Value ${text} out of range for Intl.NumberFormat options property useGrouping`,
          );
        }
      }

      const signDisplay = readEnumOption(
        source,
        "signDisplay",
        ["auto", "never", "always", "exceptZero", "negative"],
        "auto",
        "Intl.NumberFormat",
      );

      this._locale = locale;
      this._locData = lookupLocaleTable(NUMBER_LOCALES, locale, "en");
      this._numberingSystem = numberingSystem;
      this._style = style;
      this._currency = style === "currency" ? currency : undefined;
      this._currencyDisplay = style === "currency" ? currencyDisplay : undefined;
      this._currencySign = style === "currency" ? currencySign : undefined;
      this._unit = style === "unit" ? unit : undefined;
      this._unitDisplay = style === "unit" ? unitDisplay : undefined;
      this._notation = notation;
      this._compactDisplay = notation === "compact" ? compactDisplay : undefined;
      this._useGrouping = useGrouping;
      this._signDisplay = signDisplay;
      this._digits = digits;
    }

    get [Symbol.toStringTag]() { return "Intl.NumberFormat"; }

    get format() {
      if (!(this instanceof NumberFormat)) {
        throw new TypeError(
          "Method get Intl.NumberFormat.prototype.format called on incompatible receiver",
        );
      }
      if (this.#format === undefined) {
        const formatter = this;
        const bound = (value) =>
          formatNumberPartsInternal(formatter, toIntlMathValue(value))
            .map((part) => part.value)
            .join("");
        Object.defineProperty(bound, "name", { value: "", configurable: true });
        this.#format = bound;
      }
      return this.#format;
    }

    formatToParts(value) {
      if (!(this instanceof NumberFormat)) {
        throw new TypeError(
          "Method Intl.NumberFormat.prototype.formatToParts called on incompatible receiver",
        );
      }
      return formatNumberPartsInternal(this, toIntlMathValue(value));
    }

    formatRange(start, end) {
      if (!(this instanceof NumberFormat)) {
        throw new TypeError(
          "Method Intl.NumberFormat.prototype.formatRange called on incompatible receiver",
        );
      }
      return formatNumberRangeParts(this, start, end).map((part) => part.value).join("");
    }

    formatRangeToParts(start, end) {
      if (!(this instanceof NumberFormat)) {
        throw new TypeError(
          "Method Intl.NumberFormat.prototype.formatRangeToParts called on incompatible receiver",
        );
      }
      return formatNumberRangeParts(this, start, end);
    }

    resolvedOptions() {
      if (!(this instanceof NumberFormat)) {
        throw new TypeError(
          "Method Intl.NumberFormat.prototype.resolvedOptions called on incompatible receiver",
        );
      }
      const result = {
        locale: this._locale,
        numberingSystem: this._numberingSystem,
        style: this._style,
      };
      if (this._style === "currency") {
        result.currency = this._currency;
        result.currencyDisplay = this._currencyDisplay;
        result.currencySign = this._currencySign;
      }
      if (this._style === "unit") {
        result.unit = this._unit;
        result.unitDisplay = this._unitDisplay;
      }
      result.minimumIntegerDigits = this._digits.minInt;
      if (this._digits.minFrac !== undefined) {
        result.minimumFractionDigits = this._digits.minFrac;
        result.maximumFractionDigits = this._digits.maxFrac;
      }
      if (this._digits.minSig !== undefined) {
        result.minimumSignificantDigits = this._digits.minSig;
        result.maximumSignificantDigits = this._digits.maxSig;
      }
      result.useGrouping = this._useGrouping;
      result.notation = this._notation;
      if (this._notation === "compact") result.compactDisplay = this._compactDisplay;
      result.signDisplay = this._signDisplay;
      result.roundingIncrement = this._digits.roundingIncrement;
      result.roundingMode = this._digits.roundingMode;
      result.roundingPriority = this._digits.roundingPriority;
      result.trailingZeroDisplay = this._digits.trailingZeroDisplay;
      return result;
    }
  }, true);

  const naturalCompare = (left, right, numeric) => {
    if (!numeric) return left < right ? -1 : left > right ? 1 : 0;
    const a = left.match(/\d+|\D+/g) || [];
    const b = right.match(/\d+|\D+/g) || [];
    const count = Math.min(a.length, b.length);
    for (let index = 0; index < count; index++) {
      if (a[index] === b[index]) continue;
      const an = /^\d+$/.test(a[index]);
      const bn = /^\d+$/.test(b[index]);
      if (an && bn) {
        const difference = Number(a[index]) - Number(b[index]);
        if (difference !== 0) return difference < 0 ? -1 : 1;
        if (a[index].length !== b[index].length) return a[index].length < b[index].length ? -1 : 1;
      } else {
        return a[index] < b[index] ? -1 : 1;
      }
    }
    return a.length < b.length ? -1 : a.length > b.length ? 1 : 0;
  };
  install("Collator", class Collator {
    #compare;

    constructor(locales, options) {
      if (options === null) {
        throw new TypeError("Cannot convert undefined or null to object");
      }
      const source = options === undefined ? {} : Object(options);
      let collation = "default";
      if (source.collation !== undefined) {
        const text = toStringValue(source.collation);
        if (!UNICODE_TYPE_RE.test(text)) {
          throw new RangeError(`Invalid collation : ${text}`);
        }
        const lower = text.toLowerCase();
        if (lower === "emoji" || lower === "eor") collation = lower;
      }
      this._locale = locales;
      this._options = source;
      this._collation = collation;
    }
    get compare() {
      if (this.#compare === undefined) {
        const formatter = this;
        const bound = (left, right) =>
          naturalCompare(
            toStringValue(left),
            toStringValue(right),
            Boolean(formatter._options.numeric),
          );
        Object.defineProperty(bound, "name", { value: "", configurable: true });
        this.#compare = bound;
      }
      return this.#compare;
    }
    resolvedOptions() {
      return {
        locale: this._locale || "en-US",
        usage: this._options.usage || "sort",
        sensitivity: this._options.sensitivity || "variant",
        ignorePunctuation: Boolean(this._options.ignorePunctuation),
        collation: this._collation,
        numeric: Boolean(this._options.numeric),
        caseFirst: this._options.caseFirst || "false",
      };
    }
  }, true);

  // CLDR 48.0 cardinal & ordinal plural rules covering major language families.
  const PLURAL_CARDINAL_CATS = {
    en: ["one", "other"], de: ["one", "other"], nl: ["one", "other"],
    sv: ["one", "other"], da: ["one", "other"], nb: ["one", "other"], no: ["one", "other"],
    es: ["one", "many", "other"], it: ["one", "many", "other"],
    pt: ["one", "many", "other"], fr: ["one", "many", "other"],
    ja: ["other"], zh: ["other"], ko: ["other"], vi: ["other"], th: ["other"], id: ["other"],
    ru: ["one", "few", "many", "other"], uk: ["one", "few", "many", "other"],
    pl: ["one", "few", "many", "other"], cs: ["one", "few", "many", "other"],
    sk: ["one", "few", "many", "other"],
    ar: ["zero", "one", "two", "few", "many", "other"],
    he: ["one", "two", "other"],
    tr: ["one", "other"], hi: ["one", "other"],
  };

  const PLURAL_ORDINAL_CATS = {
    en: ["one", "two", "few", "other"],
    sv: ["one", "other"],
    fr: ["one", "other"],
    vi: ["one", "other"],
    it: ["many", "other"],
    uk: ["few", "other"],
    hi: ["one", "two", "few", "many", "other"],
  };

  // CLDR plural range overrides where selectRange(c1, c2) differs from c2.
  const PLURAL_RANGE_OVERRIDES = {
    en: { "one+one": "other", "other+one": "other" },
    de: { "one+one": "other" },
    nl: { "one+one": "other" },
    sv: { "one+one": "other", "other+one": "other" },
    nb: { "one+one": "other", "other+one": "other" },
    no: { "one+one": "other", "other+one": "other" },
    es: {
      "one+one": "other", "one+many": "other", "many+one": "other",
      "many+many": "other", "other+one": "other", "other+many": "other",
    },
    it: {
      "one+one": "other", "one+many": "other", "many+one": "other",
      "many+many": "other", "other+many": "other",
    },
    pt: {
      "one+many": "other", "many+one": "other", "many+many": "other",
      "other+one": "other", "other+many": "other",
    },
    fr: {
      "one+many": "other", "many+one": "other", "many+many": "other",
      "other+one": "other", "other+many": "other",
    },
    pl: { "one+one": "other", "few+one": "other" },
    cs: { "one+one": "other", "few+one": "other" },
    sk: { "one+one": "other", "few+one": "other" },
    ar: {
      "zero+zero": "other", "zero+one": "zero", "zero+two": "zero",
      "one+zero": "other", "one+one": "other", "one+two": "other",
      "two+zero": "other", "two+one": "other", "two+two": "other",
      "few+zero": "other", "few+one": "other", "few+two": "other",
      "many+zero": "other", "many+one": "other", "many+two": "other",
      "other+zero": "other", "other+one": "other", "other+two": "other",
    },
    he: {
      "one+one": "other", "one+two": "other",
      "two+one": "other", "two+two": "other",
      "other+one": "other", "other+two": "other",
    },
    tr: { "one+one": "other" },
    hi: { "other+one": "other" },
  };

  const selectPluralCategory = (lang, type, intDigits, fracDigits, compactExp) => {
    const c = compactExp || 0;
    let effInt = intDigits;
    let effFrac = fracDigits;
    if (c > 0) {
      if (effFrac.length >= c) {
        effInt = effInt + effFrac.slice(0, c);
        effFrac = effFrac.slice(c);
      } else {
        effInt = effInt + effFrac + "0".repeat(c - effFrac.length);
        effFrac = "";
      }
    }
    const v = effFrac.length;
    const iBig = BigInt(effInt);
    const trimmedFrac = effFrac.replace(/0+$/, "");
    const tIsZero = trimmedFrac.length === 0;
    const isInt = v === 0;
    const isExactIntVal = tIsZero;
    const i10 = Number(iBig % 10n);
    const i100 = Number(iBig % 100n);

    if (type === "ordinal") {
      if (!isExactIntVal) return "other";
      switch (lang) {
        case "en":
          if (i10 === 1 && i100 !== 11) return "one";
          if (i10 === 2 && i100 !== 12) return "two";
          if (i10 === 3 && i100 !== 13) return "few";
          return "other";
        case "sv":
          if ((i10 === 1 || i10 === 2) && i100 !== 11 && i100 !== 12) return "one";
          return "other";
        case "fr":
        case "vi":
          return iBig === 1n ? "one" : "other";
        case "it":
          return (iBig === 11n || iBig === 8n || iBig === 80n || iBig === 800n) ? "many" : "other";
        case "uk":
          return (i10 === 3 && i100 !== 13) ? "few" : "other";
        case "hi":
          if (iBig === 1n) return "one";
          if (iBig === 2n || iBig === 3n) return "two";
          if (iBig === 4n) return "few";
          if (iBig === 6n) return "many";
          return "other";
        default:
          return "other";
      }
    }

    // Cardinal rules.
    const romanceMany = () =>
      (c === 0 && iBig !== 0n && iBig % 1000000n === 0n && isInt) || c < 0 || c > 5;

    switch (lang) {
      case "ja": case "zh": case "ko": case "vi": case "th": case "id":
        return "other";
      case "da":
        if ((iBig === 1n && isExactIntVal) || (!tIsZero && (iBig === 0n || iBig === 1n))) {
          return "one";
        }
        return "other";
      case "es":
        if (iBig === 1n && isExactIntVal) return "one";
        if (romanceMany()) return "many";
        return "other";
      case "it":
        if (iBig === 1n && isInt) return "one";
        if (romanceMany()) return "many";
        return "other";
      case "pt":
      case "fr":
        if (iBig === 0n || iBig === 1n) return "one";
        if (romanceMany()) return "many";
        return "other";
      case "ru":
      case "uk":
        if (isInt) {
          if (i10 === 1 && i100 !== 11) return "one";
          if (i10 >= 2 && i10 <= 4 && (i100 < 12 || i100 > 14)) return "few";
          if (i10 === 0 || (i10 >= 5 && i10 <= 9) || (i100 >= 11 && i100 <= 14)) return "many";
        }
        return "other";
      case "pl":
        if (isInt) {
          if (iBig === 1n) return "one";
          if (i10 >= 2 && i10 <= 4 && (i100 < 12 || i100 > 14)) return "few";
          if ((iBig !== 1n && (i10 === 0 || i10 === 1)) ||
              (i10 >= 5 && i10 <= 9) || (i100 >= 12 && i100 <= 14)) {
            return "many";
          }
        }
        return "other";
      case "cs":
      case "sk":
        if (isInt && iBig === 1n) return "one";
        if (isInt && iBig >= 2n && iBig <= 4n) return "few";
        if (!isInt) return "many";
        return "other";
      case "ar":
        if (iBig === 0n && isExactIntVal) return "zero";
        if (iBig === 1n && isExactIntVal) return "one";
        if (iBig === 2n && isExactIntVal) return "two";
        if (isExactIntVal && i100 >= 3 && i100 <= 10) return "few";
        if (isExactIntVal && i100 >= 11 && i100 <= 99) return "many";
        return "other";
      case "he":
        if ((iBig === 1n && isInt) || (iBig === 0n && !isInt)) return "one";
        if (iBig === 2n && isInt) return "two";
        return "other";
      case "tr":
        return (iBig === 1n && isExactIntVal) ? "one" : "other";
      case "hi":
        return (iBig === 0n || (iBig === 1n && isExactIntVal)) ? "one" : "other";
      default:
        // en, de, nl, sv, nb, no, and fallback
        return (iBig === 1n && isInt) ? "one" : "other";
    }
  };

  install("PluralRules", class PluralRules {
    #locale;
    #lang;
    #type;
    #notation;
    #compactDisplay;
    #digits;

    constructor(locales, options) {
      this.#locale = resolveIntlLocale(locales);
      this.#lang = localeParts(this.#locale).lang;
      const source = coerceOptions(options);
      readEnumOption(source, "localeMatcher", ["lookup", "best fit"], "best fit", "Intl.PluralRules");
      this.#type = readEnumOption(source, "type", ["cardinal", "ordinal"], "cardinal", "Intl.PluralRules");
      this.#notation = readEnumOption(
        source,
        "notation",
        ["standard", "scientific", "engineering", "compact"],
        "standard",
        "Intl.PluralRules",
      );
      const compactDisplay = readEnumOption(
        source,
        "compactDisplay",
        ["short", "long"],
        "short",
        "Intl.PluralRules",
      );
      if (this.#notation === "compact") {
        this.#compactDisplay = compactDisplay;
      }
      this.#digits = resolveDigitOptions(source, 0, 3, this.#notation, "Intl.PluralRules");
    }

    get [Symbol.toStringTag]() { return "Intl.PluralRules"; }

    select(value) {
      const num = +value;
      if (!Number.isFinite(num)) return "other";
      const dec = toIntlMathValue(num);
      let compactExp = 0;
      let formatted;
      if (this.#notation === "compact" && dec.digits !== "0") {
        const locData = lookupLocaleTable(NUMBER_LOCALES, this.#locale, "en");
        const tiers = this.#compactDisplay === "long" ? locData.cL : locData.cS;
        let tier = selectCompactTier(tiers, dec.mag);
        let divExp = tier ? tier[1] : 0;
        formatted = formatNumericToString(
          this.#digits,
          { kind: "finite", negative: dec.negative, digits: dec.digits, mag: dec.mag - divExp },
        );
        if (!formatted.isZero) {
          const nextTier = selectCompactTier(tiers, formatted.mag + divExp);
          if (nextTier !== tier) {
            tier = nextTier;
            divExp = tier ? tier[1] : 0;
            formatted = formatNumericToString(
              this.#digits,
              { kind: "finite", negative: dec.negative, digits: dec.digits, mag: dec.mag - divExp },
            );
          }
        }
        compactExp = divExp;
      } else {
        formatted = formatNumericToString(this.#digits, dec);
      }
      return selectPluralCategory(
        this.#lang,
        this.#type,
        formatted.intDigits,
        formatted.fracDigits,
        compactExp,
      );
    }

    selectRange(start, end) {
      if (start === undefined) throw new TypeError("Invalid startRange : undefined");
      if (end === undefined) throw new TypeError("Invalid endRange : undefined");
      const s = +start;
      const e = +end;
      if (Number.isNaN(s)) throw new RangeError("Invalid startRange : NaN");
      if (Number.isNaN(e)) throw new RangeError("Invalid endRange : NaN");
      const c1 = this.select(s);
      const c2 = this.select(e);
      if (this.#type === "ordinal") return c2;
      const overrides = PLURAL_RANGE_OVERRIDES[this.#lang];
      return overrides?.[`${c1}+${c2}`] ?? c2;
    }

    resolvedOptions() {
      const cats = this.#type === "ordinal"
        ? (PLURAL_ORDINAL_CATS[this.#lang] ?? ["other"])
        : (PLURAL_CARDINAL_CATS[this.#lang] ?? ["one", "other"]);
      const result = {
        locale: this.#locale,
        type: this.#type,
        notation: this.#notation,
        minimumIntegerDigits: this.#digits.minInt,
      };
      if (this.#digits.minFrac !== undefined) {
        result.minimumFractionDigits = this.#digits.minFrac;
        result.maximumFractionDigits = this.#digits.maxFrac;
      }
      if (this.#digits.minSig !== undefined) {
        result.minimumSignificantDigits = this.#digits.minSig;
        result.maximumSignificantDigits = this.#digits.maxSig;
      }
      result.pluralCategories = cats.slice();
      result.roundingIncrement = this.#digits.roundingIncrement;
      result.roundingMode = this.#digits.roundingMode;
      result.roundingPriority = this.#digits.roundingPriority;
      result.trailingZeroDisplay = this.#digits.trailingZeroDisplay;
      if (this.#notation === "compact") result.compactDisplay = this.#compactDisplay;
      return result;
    }
  });

  // CLDR 48.0 ListFormat patterns: [pair, middle, end] per type/style.
  const LIST_PATTERNS = {
    en: {
      conjunction: {
        long: [" and ", ", ", ", and "],
        short: [" & ", ", ", ", & "],
        narrow: [", ", ", ", ", "],
      },
      disjunction: {
        long: [" or ", ", ", ", or "],
        short: [" or ", ", ", ", or "],
        narrow: [" or ", ", ", ", or "],
      },
      unit: {
        long: [", ", ", ", ", "],
        short: [", ", ", ", ", "],
        narrow: [" ", " ", " "],
      },
    },
    "en-GB": {
      conjunction: {
        long: [" and ", ", ", " and "],
        short: [" and ", ", ", " and "],
        narrow: [", ", ", ", ", "],
      },
      disjunction: {
        long: [" or ", ", ", " or "],
        short: [" or ", ", ", " or "],
        narrow: [" or ", ", ", " or "],
      },
      unit: {
        long: [", ", ", ", ", "],
        short: [", ", ", ", ", "],
        narrow: [" ", " ", " "],
      },
    },
    zh: {
      conjunction: {
        long: ["\u548c", "\u3001", "\u548c"],
        short: ["\u548c", "\u3001", "\u548c"],
        narrow: ["\u3001", "\u3001", "\u3001"],
      },
      disjunction: {
        long: ["\u6216", "\u3001", "\u6216"],
        short: ["\u6216", "\u3001", "\u6216"],
        narrow: ["\u6216", "\u3001", "\u6216"],
      },
      unit: {
        long: ["", "", ""],
        short: ["", "", ""],
        narrow: ["", "", ""],
      },
    },
    "zh-TW": {
      conjunction: {
        long: ["\u548c", "\u3001", "\u548c"],
        short: ["\u548c", "\u3001", "\u548c"],
        narrow: ["\u3001", "\u3001", "\u548c"],
      },
      disjunction: {
        long: ["\u6216", "\u3001", "\u6216"],
        short: ["\u6216", "\u3001", "\u6216"],
        narrow: ["\u6216", "\u3001", "\u6216"],
      },
      unit: {
        long: [" ", " ", " "],
        short: [" ", " ", " "],
        narrow: ["", "", ""],
      },
    },
    ja: {
      conjunction: {
        long: ["\u3001", "\u3001", "\u3001"],
        short: ["\u3001", "\u3001", "\u3001"],
        narrow: ["\u3001", "\u3001", "\u3001"],
      },
      disjunction: {
        long: ["\u307e\u305f\u306f", "\u3001", "\u3001\u307e\u305f\u306f"],
        short: ["\u307e\u305f\u306f", "\u3001", "\u3001\u307e\u305f\u306f"],
        narrow: ["\u307e\u305f\u306f", "\u3001", "\u3001\u307e\u305f\u306f"],
      },
      unit: {
        long: [" ", " ", " "],
        short: [" ", " ", " "],
        narrow: ["", "", ""],
      },
    },
    de: {
      conjunction: {
        long: [" und ", ", ", " und "],
        short: [" und ", ", ", " und "],
        narrow: [" und ", ", ", " und "],
      },
      disjunction: {
        long: [" oder ", ", ", " oder "],
        short: [" oder ", ", ", " oder "],
        narrow: [" oder ", ", ", " oder "],
      },
      unit: {
        long: [", ", ", ", " und "],
        short: [", ", ", ", " und "],
        narrow: [", ", ", ", " und "],
      },
    },
    fr: {
      conjunction: {
        long: [" et ", ", ", " et "],
        short: [" et ", ", ", " et "],
        narrow: [", ", ", ", ", "],
      },
      disjunction: {
        long: [" ou ", ", ", " ou "],
        short: [" ou ", ", ", " ou "],
        narrow: [" ou ", ", ", " ou "],
      },
      unit: {
        long: [" et ", ", ", " et "],
        short: [" et ", ", ", " et "],
        narrow: [" ", " ", " "],
      },
    },
    es: {
      conjunction: {
        long: [" y ", ", ", " y "],
        short: [" y ", ", ", " y "],
        narrow: [" y ", ", ", " y "],
      },
      disjunction: {
        long: [" o ", ", ", " o "],
        short: [" o ", ", ", " o "],
        narrow: [" o ", ", ", " o "],
      },
      unit: {
        long: [" y ", ", ", " y "],
        short: [" y ", ", ", ", "],
        narrow: [" ", " ", " "],
      },
    },
    ko: {
      conjunction: {
        long: [" \ubc0f ", ", ", " \ubc0f "],
        short: [" \ubc0f ", ", ", " \ubc0f "],
        narrow: [" \ubc0f ", ", ", " \ubc0f "],
      },
      disjunction: {
        long: [" \ub610\ub294 ", ", ", " \ub610\ub294 "],
        short: [" \ub610\ub294 ", ", ", " \ub610\ub294 "],
        narrow: [" \ub610\ub294 ", ", ", " \ub610\ub294 "],
      },
      unit: {
        long: [" ", " ", " "],
        short: [" ", " ", " "],
        narrow: [" ", " ", " "],
      },
    },
    pt: {
      conjunction: {
        long: [" e ", ", ", " e "],
        short: [" e ", ", ", " e "],
        narrow: [", ", ", ", ", "],
      },
      disjunction: {
        long: [" ou ", ", ", " ou "],
        short: [" ou ", ", ", " ou "],
        narrow: [" ou ", ", ", " ou "],
      },
      unit: {
        long: [" e ", ", ", " e "],
        short: [" e ", ", ", " e "],
        narrow: [" ", " ", " "],
      },
    },
    it: {
      conjunction: {
        long: [" e ", ", ", " e "],
        short: [" e ", ", ", " e "],
        narrow: [" e ", ", ", " e "],
      },
      disjunction: {
        long: [" o ", ", ", " o "],
        short: [" o ", ", ", " o "],
        narrow: [" o ", ", ", " o "],
      },
      unit: {
        long: [" e ", ", ", " e "],
        short: [" e ", ", ", " e "],
        narrow: [" ", " ", " "],
      },
    },
    ru: {
      conjunction: {
        long: [" \u0438 ", ", ", " \u0438 "],
        short: [" \u0438 ", ", ", " \u0438 "],
        narrow: [", ", ", ", ", "],
      },
      disjunction: {
        long: [" \u0438\u043b\u0438 ", ", ", " \u0438\u043b\u0438 "],
        short: [" \u0438\u043b\u0438 ", ", ", " \u0438\u043b\u0438 "],
        narrow: [" \u0438\u043b\u0438 ", ", ", " \u0438\u043b\u0438 "],
      },
      unit: {
        long: [" ", " ", " "],
        short: [" ", " ", " "],
        narrow: [" ", " ", " "],
      },
    },
  };
  LIST_PATTERNS["zh-Hant"] = LIST_PATTERNS["zh-TW"];
  LIST_PATTERNS["zh-HK"] = LIST_PATTERNS["zh-TW"];

  const stringListFromIterable = (values) => {
    if (values === undefined) return [];
    const items = [];
    for (const value of values) {
      if (typeof value !== "string") {
        throw new TypeError(`Iterable yielded ${String(value)} which is not a string`);
      }
      items.push(value);
    }
    return items;
  };

  const listParts = (pattern, values) => {
    const items = stringListFromIterable(values);
    const parts = [];
    const [pairSep, midSep, endSep] = pattern;
    for (let index = 0; index < items.length; index += 1) {
      if (index > 0) {
        const sep = items.length === 2
          ? pairSep
          : index === items.length - 1
          ? endSep
          : midSep;
        if (sep !== "") parts.push({ type: "literal", value: sep });
      }
      parts.push({ type: "element", value: items[index] });
    }
    return parts;
  };

  install("ListFormat", class ListFormat {
    #locale;
    #type;
    #style;
    #pattern;

    constructor(locales, options) {
      this.#locale = resolveIntlLocale(locales);
      const source = getOptionsObject(options);
      readEnumOption(source, "localeMatcher", ["lookup", "best fit"], "best fit", "Intl.ListFormat");
      this.#type = readEnumOption(
        source,
        "type",
        ["conjunction", "disjunction", "unit"],
        "conjunction",
        "Intl.ListFormat",
      );
      this.#style = readEnumOption(
        source,
        "style",
        ["long", "short", "narrow"],
        "long",
        "Intl.ListFormat",
      );
      const table = lookupLocaleTable(LIST_PATTERNS, this.#locale, "en");
      this.#pattern = table[this.#type][this.#style];
    }

    get [Symbol.toStringTag]() { return "Intl.ListFormat"; }

    formatToParts(values) { return listParts(this.#pattern, values); }
    format(values) { return listParts(this.#pattern, values).map((part) => part.value).join(""); }
    resolvedOptions() {
      return {
        locale: this.#locale,
        type: this.#type,
        style: this.#style,
      };
    }
  });

  install("Locale", class Locale {
    constructor(tag, options) {
      const parts = String(tag).split("-");
      let index = 0;
      const language = (parts[index++] || "und").toLowerCase();
      let script;
      let region;
      if (parts[index] && /^[A-Za-z]{4}$/.test(parts[index])) {
        const value = parts[index++].toLowerCase();
        script = value[0].toUpperCase() + value.slice(1);
      }
      if (parts[index] && (/^[A-Za-z]{2}$/.test(parts[index]) || /^\d{3}$/.test(parts[index]))) {
        region = parts[index++].toUpperCase();
      }
      const variants = [];
      while (parts[index] && parts[index].length !== 1) {
        variants.push(parts[index++].toLowerCase());
      }
      const optionsObject = options || {};
      this.language = language;
      this.script = script;
      this.region = region;
      this.variants = variants.length ? variants.join("-") : undefined;
      this.calendar = optionsObject.calendar;
      this.caseFirst = optionsObject.caseFirst;
      this.collation = optionsObject.collation;
      this.hourCycle = optionsObject.hourCycle;
      this.numberingSystem = optionsObject.numberingSystem;
      this.numeric = Boolean(optionsObject.numeric);
      this.baseName = [language, script, region, this.variants].filter(Boolean).join("-");
    }
    toString() { return this.baseName; }
    get [Symbol.toStringTag]() { return "Intl.Locale"; }
  });

  const invalidLanguageTag = (tag) => {
    throw new RangeError(`Invalid language tag: ${tag}`);
  };

  const parseLocaleTag = (input) => {
    const tag = typeof input === "string" ? input : toStringValue(input);
    if (tag.length === 0 || !/^[A-Za-z0-9]+(?:-[A-Za-z0-9]+)*$/.test(tag)) {
      invalidLanguageTag(tag);
    }
    const parts = tag.split("-");
    const language = parts[0];
    if (!/^[A-Za-z]{2,3}$/.test(language) && !/^[A-Za-z]{5,8}$/.test(language)) {
      invalidLanguageTag(tag);
    }
    const base = [language.toLowerCase()];
    let index = 1;
    if (index < parts.length && /^[A-Za-z]{4}$/.test(parts[index])) {
      const script = parts[index++].toLowerCase();
      base.push(script[0].toUpperCase() + script.slice(1));
    }
    if (index < parts.length &&
        (/^[A-Za-z]{2}$/.test(parts[index]) || /^\d{3}$/.test(parts[index]))) {
      base.push(parts[index++].toUpperCase());
    }
    while (index < parts.length &&
           (/^[A-Za-z0-9]{5,8}$/.test(parts[index]) ||
            /^\d[A-Za-z0-9]{3}$/.test(parts[index]))) {
      base.push(parts[index++].toLowerCase());
    }
    const extension = [];
    while (index < parts.length) {
      const singleton = parts[index++];
      if (singleton.length !== 1) invalidLanguageTag(tag);
      const privateUse = singleton.toLowerCase() === "x";
      const pattern = privateUse ? /^[A-Za-z0-9]{1,8}$/ : /^[A-Za-z0-9]{2,8}$/;
      const start = extension.length;
      extension.push(singleton.toLowerCase());
      while (index < parts.length && parts[index].length !== 1) {
        const segment = parts[index++];
        if (!pattern.test(segment)) invalidLanguageTag(tag);
        extension.push(segment.toLowerCase());
      }
      if (extension.length === start + 1) invalidLanguageTag(tag);
    }
    const baseTag = base.join("-");
    return {
      language: language.toLowerCase(),
      base: baseTag,
      full: extension.length === 0 ? baseTag : `${baseTag}-${extension.join("-")}`,
    };
  };

  const canonicalizeLocaleList = (locales) => {
    if (locales === undefined) return [];
    if (typeof locales === "string") return [parseLocaleTag(locales)];
    if (locales === null) {
      throw new TypeError("Cannot convert undefined or null to object");
    }
    if (Array.isArray(locales)) {
      const tags = [];
      for (const entry of locales) {
        if (typeof entry === "string") {
          tags.push(parseLocaleTag(entry));
        } else if (entry !== null && typeof entry === "object") {
          tags.push(parseLocaleTag(toStringValue(entry)));
        } else {
          throw new TypeError("Language ID should be string or object.");
        }
      }
      return tags;
    }
    const LocaleCtor = intl.Locale;
    if (typeof LocaleCtor === "function" && locales instanceof LocaleCtor) {
      return [parseLocaleTag(toStringValue(locales))];
    }
    return [];
  };

  const resolveDisplayNamesLocale = (locales, data) => {
    for (const tag of canonicalizeLocaleList(locales)) {
      const language = tag.language;
      if (language === "und") continue;
      const canonical = data.languageAliases[language] ?? language;
      if (data.languages[language] !== undefined || data.languages[canonical] !== undefined) {
        if (canonical === language) return tag.base;
        return `${canonical}${tag.base.slice(language.length)}`;
      }
    }
    return "en-US";
  };

  const parseDisplayLanguageTag = (tag) => {
    if (!/^[A-Za-z0-9]+(?:-[A-Za-z0-9]+)*$/.test(tag)) {
      throw new RangeError("invalid_argument");
    }
    const parts = tag.split("-");
    const language = parts[0];
    if (!/^[A-Za-z]{2,3}$/.test(language) && !/^[A-Za-z]{5,8}$/.test(language)) {
      throw new RangeError("invalid_argument");
    }
    const parsed = {
      language: language.toLowerCase(),
      script: undefined,
      region: undefined,
      variants: [],
    };
    let index = 1;
    if (index < parts.length && /^[A-Za-z]{4}$/.test(parts[index])) {
      const script = parts[index++].toLowerCase();
      parsed.script = script[0].toUpperCase() + script.slice(1);
    }
    if (index < parts.length &&
        (/^[A-Za-z]{2}$/.test(parts[index]) || /^\d{3}$/.test(parts[index]))) {
      parsed.region = parts[index++].toUpperCase();
    }
    while (index < parts.length) {
      const variant = parts[index++];
      if (!/^[A-Za-z0-9]{5,8}$/.test(variant) && !/^\d[A-Za-z0-9]{3}$/.test(variant)) {
        throw new RangeError("invalid_argument");
      }
      parsed.variants.push(variant.toLowerCase());
    }
    return parsed;
  };

  const displayLanguageName = (data, parsed, style, fallback, languageDisplay) => {
    const variantNames = [];
    let unknownVariant = false;
    for (const variant of parsed.variants) {
      const name = data.variants[variant];
      if (name === undefined) {
        unknownVariant = true;
        variantNames.push(variant.toUpperCase());
      } else {
        variantNames.push(name);
      }
    }
    if (unknownVariant && fallback === "none") return undefined;

    const rawLanguage = parsed.language;
    const canonicalLanguage = data.languageAliases[rawLanguage] ?? rawLanguage;
    const languageName = data.languages[rawLanguage] ?? data.languages[canonicalLanguage];
    const shortName = data.languageShort[rawLanguage] ?? data.languageShort[canonicalLanguage];
    let baseName;
    if (rawLanguage === "und") {
      baseName = fallback === "none" ? undefined : "root";
    } else if (languageName === undefined) {
      baseName = undefined;
    } else {
      baseName = style === "long" ? languageName : (shortName ?? languageName);
    }

    if (baseName === undefined) {
      if (fallback === "none") return undefined;
      const parts = [];
      if (parsed.script !== undefined) {
        const scriptName = data.scripts[parsed.script];
        parts.push(scriptName === undefined
          ? parsed.script
          : style === "long" ? scriptName : (data.scriptShort[parsed.script] ?? scriptName));
      }
      if (parsed.region !== undefined) {
        const regionName = data.regions[parsed.region];
        parts.push(regionName === undefined
          ? parsed.region
          : style === "long" ? regionName : (data.regionShort[parsed.region] ?? regionName));
      }
      parts.push(...variantNames);
      return parts.length === 0 ? rawLanguage : `${rawLanguage} (${parts.join(", ")})`;
    }

    const components = [];
    if (parsed.script !== undefined) {
      const scriptName = data.scripts[parsed.script];
      if (scriptName === undefined) {
        if (fallback === "none") return undefined;
        components.push(parsed.script);
      } else {
        components.push(
          style === "long" ? scriptName : (data.scriptShort[parsed.script] ?? scriptName),
        );
      }
    }
    if (parsed.region !== undefined) {
      const regionName = data.regions[parsed.region];
      if (regionName === undefined) {
        if (fallback === "none") return undefined;
        components.push(parsed.region);
      } else {
        components.push(
          style === "long" ? regionName : (data.regionShort[parsed.region] ?? regionName),
        );
      }
    }
    if (parsed.script !== undefined || parsed.region !== undefined) {
      const keyParts = [canonicalLanguage];
      if (parsed.script !== undefined) keyParts.push(parsed.script);
      if (parsed.region !== undefined) keyParts.push(parsed.region);
      const key = keyParts.join("-");
      if (languageDisplay === "dialect" && data.languageDialects[key] !== undefined) {
        const dialect = style === "long"
          ? data.languageDialects[key]
          : (data.languageDialectShort[key] ?? data.languageDialects[key]);
        return variantNames.length === 0
          ? dialect
          : `${dialect} (${variantNames.join(", ")})`;
      }
    }
    const parts = components.concat(variantNames);
    return parts.length === 0 ? baseName : `${baseName} (${parts.join(", ")})`;
  };

  install("DisplayNames", class DisplayNames {
    #locale;
    #style;
    #type;
    #fallback;
    #languageDisplay;

    static supportedLocalesOf(locales) {
      const data = getDisplayNamesData();
      return canonicalizeLocaleList(locales)
        .filter(({ language }) =>
          language !== "und" &&
          (data.languages[language] !== undefined ||
           data.languageAliases[language] !== undefined))
        .map(({ full }) => full);
    }

    constructor(locales, options) {
      if (options === null || typeof options !== "object" || Array.isArray(options)) {
        throw new TypeError("invalid_argument");
      }
      const data = getDisplayNamesData();
      const enumOption = (name, values, value) => {
        const raw = options[name];
        if (raw === undefined) return value;
        const text = toStringValue(raw);
        if (!values.includes(text)) {
          throw new RangeError(
            `Value ${text} out of range for Intl.DisplayNames options property ${name}`,
          );
        }
        return text;
      };
      enumOption("localeMatcher", ["lookup", "best fit"], "best fit");
      const style = enumOption("style", ["long", "short", "narrow"], "long");
      const rawType = options.type;
      if (rawType === undefined) throw new TypeError("invalid_argument");
      const type = toStringValue(rawType);
      if (!["language", "region", "script", "currency", "calendar", "dateTimeField"]
        .includes(type)) {
        throw new RangeError(
          `Value ${type} out of range for Intl.DisplayNames options property type`,
        );
      }
      const fallback = enumOption("fallback", ["code", "none"], "code");
      const languageDisplay = enumOption(
        "languageDisplay",
        ["dialect", "standard"],
        "dialect",
      );
      this.#locale = resolveDisplayNamesLocale(locales, data);
      this.#style = style;
      this.#type = type;
      this.#fallback = fallback;
      this.#languageDisplay = languageDisplay;
    }

    resolvedOptions() {
      const result = {
        locale: this.#locale,
        style: this.#style,
        type: this.#type,
        fallback: this.#fallback,
      };
      if (this.#type === "language") result.languageDisplay = this.#languageDisplay;
      return result;
    }

    get [Symbol.toStringTag]() { return "Intl.DisplayNames"; }

    of(code) {
      const data = getDisplayNamesData();
      const text = toStringValue(code);
      const style = this.#style;
      const fallback = this.#fallback;
      if (this.#type === "language") {
        return displayLanguageName(
          data,
          parseDisplayLanguageTag(text),
          style,
          fallback,
          this.#languageDisplay,
        );
      }
      if (this.#type === "region") {
        if (!/^(?:[A-Za-z]{2}|\d{3})$/.test(text)) {
          throw new RangeError("invalid_argument");
        }
        let name = data.regions[text];
        if (name === undefined) return fallback === "none" ? undefined : text;
        if (style !== "long") name = data.regionShort[text] ?? name;
        return name;
      }
      if (this.#type === "script") {
        if (text === "") return fallback === "none" ? undefined : "";
        if (!/^[A-Za-z]{4}$/.test(text)) throw new RangeError("invalid_argument");
        let name = data.scripts[text];
        if (name === undefined) return fallback === "none" ? undefined : text;
        if (style !== "long") name = data.scriptShort[text] ?? name;
        return name;
      }
      if (this.#type === "currency") {
        if (!/^[A-Za-z]{3}$/.test(text)) throw new RangeError("invalid_argument");
        const name = data.currencies[text.toUpperCase()];
        return name === undefined ? (fallback === "none" ? undefined : text) : name;
      }
      if (this.#type === "calendar") {
        if (!/^[A-Za-z0-9]{3,8}(?:-[A-Za-z0-9]{3,8})*$/.test(text)) {
          throw new RangeError("invalid_argument");
        }
        const name = data.calendars[text];
        return name === undefined ? (fallback === "none" ? undefined : text) : name;
      }
      const names = data.dateTimeFields[text];
      if (names === undefined) throw new RangeError("invalid_argument");
      return names[style === "long" ? 0 : style === "short" ? 1 : 2];
    }
  });

  // CLDR 48.0 RelativeTimeFormat data for en, zh, ja, de, fr, es, ko.
  // Each unit entry: { f: [one, other] or string, p: [one, other] or string, a?: { "-2"," -1","0","1","2" } }
  // where templates use "{0}" for the formatted number.
  const RTF_UNITS = {
    year: "year", years: "year",
    quarter: "quarter", quarters: "quarter",
    month: "month", months: "month",
    week: "week", weeks: "week",
    day: "day", days: "day",
    hour: "hour", hours: "hour",
    minute: "minute", minutes: "minute",
    second: "second", seconds: "second",
  };

  const makeRtfAuto = (t0, t1, tm1, t2, tm2) => {
    const map = { "0": t0 };
    if (t1 !== undefined) map["1"] = t1;
    if (tm1 !== undefined) map["-1"] = tm1;
    if (t2 !== undefined) map["2"] = t2;
    if (tm2 !== undefined) map["-2"] = tm2;
    return map;
  };

  const RTF_DATA = {
    en: {
      long: {
        year: { f: ["in {0} year", "in {0} years"], p: ["{0} year ago", "{0} years ago"], a: makeRtfAuto("this year", "next year", "last year") },
        quarter: { f: ["in {0} quarter", "in {0} quarters"], p: ["{0} quarter ago", "{0} quarters ago"], a: makeRtfAuto("this quarter", "next quarter", "last quarter") },
        month: { f: ["in {0} month", "in {0} months"], p: ["{0} month ago", "{0} months ago"], a: makeRtfAuto("this month", "next month", "last month") },
        week: { f: ["in {0} week", "in {0} weeks"], p: ["{0} week ago", "{0} weeks ago"], a: makeRtfAuto("this week", "next week", "last week") },
        day: { f: ["in {0} day", "in {0} days"], p: ["{0} day ago", "{0} days ago"], a: makeRtfAuto("today", "tomorrow", "yesterday") },
        hour: { f: ["in {0} hour", "in {0} hours"], p: ["{0} hour ago", "{0} hours ago"], a: makeRtfAuto("this hour") },
        minute: { f: ["in {0} minute", "in {0} minutes"], p: ["{0} minute ago", "{0} minutes ago"], a: makeRtfAuto("this minute") },
        second: { f: ["in {0} second", "in {0} seconds"], p: ["{0} second ago", "{0} seconds ago"], a: makeRtfAuto("now") },
      },
      short: {
        year: { f: "in {0} yr.", p: "{0} yr. ago", a: makeRtfAuto("this yr.", "next yr.", "last yr.") },
        quarter: { f: ["in {0} qtr.", "in {0} qtrs."], p: ["{0} qtr. ago", "{0} qtrs. ago"], a: makeRtfAuto("this qtr.", "next qtr.", "last qtr.") },
        month: { f: "in {0} mo.", p: "{0} mo. ago", a: makeRtfAuto("this mo.", "next mo.", "last mo.") },
        week: { f: "in {0} wk.", p: "{0} wk. ago", a: makeRtfAuto("this wk.", "next wk.", "last wk.") },
        day: { f: ["in {0} day", "in {0} days"], p: ["{0} day ago", "{0} days ago"], a: makeRtfAuto("today", "tomorrow", "yesterday") },
        hour: { f: "in {0} hr.", p: "{0} hr. ago", a: makeRtfAuto("this hour") },
        minute: { f: "in {0} min.", p: "{0} min. ago", a: makeRtfAuto("this minute") },
        second: { f: "in {0} sec.", p: "{0} sec. ago", a: makeRtfAuto("now") },
      },
      narrow: {
        year: { f: "in {0}y", p: "{0}y ago", a: makeRtfAuto("this yr.", "next yr.", "last yr.") },
        quarter: { f: "in {0}q", p: "{0}q ago", a: makeRtfAuto("this qtr.", "next qtr.", "last qtr.") },
        month: { f: "in {0}mo", p: "{0}mo ago", a: makeRtfAuto("this mo.", "next mo.", "last mo.") },
        week: { f: "in {0}w", p: "{0}w ago", a: makeRtfAuto("this wk.", "next wk.", "last wk.") },
        day: { f: "in {0}d", p: "{0}d ago", a: makeRtfAuto("today", "tomorrow", "yesterday") },
        hour: { f: "in {0}h", p: "{0}h ago", a: makeRtfAuto("this hour") },
        minute: { f: "in {0}m", p: "{0}m ago", a: makeRtfAuto("this minute") },
        second: { f: "in {0}s", p: "{0}s ago", a: makeRtfAuto("now") },
      },
    },
    zh: {
      long: {
        year: { f: "{0}\u5e74\u540e", p: "{0}\u5e74\u524d", a: makeRtfAuto("\u4eca\u5e74", "\u660e\u5e74", "\u53bb\u5e74") },
        quarter: { f: "{0}\u4e2a\u5b63\u5ea6\u540e", p: "{0}\u4e2a\u5b63\u5ea6\u524d", a: makeRtfAuto("\u672c\u5b63\u5ea6", "\u4e0b\u5b63\u5ea6", "\u4e0a\u5b63\u5ea6") },
        month: { f: "{0}\u4e2a\u6708\u540e", p: "{0}\u4e2a\u6708\u524d", a: makeRtfAuto("\u672c\u6708", "\u4e0b\u4e2a\u6708", "\u4e0a\u4e2a\u6708") },
        week: { f: "{0}\u5468\u540e", p: "{0}\u5468\u524d", a: makeRtfAuto("\u672c\u5468", "\u4e0b\u5468", "\u4e0a\u5468") },
        day: { f: "{0}\u5929\u540e", p: "{0}\u5929\u524d", a: makeRtfAuto("\u4eca\u5929", "\u660e\u5929", "\u6628\u5929", "\u540e\u5929", "\u524d\u5929") },
        hour: { f: "{0}\u5c0f\u65f6\u540e", p: "{0}\u5c0f\u65f6\u524d", a: makeRtfAuto("\u8fd9\u4e00\u65f6\u95f4 / \u6b64\u65f6") },
        minute: { f: "{0}\u5206\u949f\u540e", p: "{0}\u5206\u949f\u524d", a: makeRtfAuto("\u6b64\u523b") },
        second: { f: "{0}\u79d2\u949f\u540e", p: "{0}\u79d2\u949f\u524d", a: makeRtfAuto("\u73b0\u5728") },
      },
      short: {
        second: { f: "{0}\u79d2\u540e", p: "{0}\u79d2\u524d", a: makeRtfAuto("\u73b0\u5728") },
      },
      narrow: {
        second: { f: "{0}\u79d2\u540e", p: "{0}\u79d2\u524d", a: makeRtfAuto("\u73b0\u5728") },
      },
    },
    ja: {
      long: {
        year: { f: "{0} \u5e74\u5f8c", p: "{0} \u5e74\u524d", a: makeRtfAuto("\u4eca\u5e74", "\u6765\u5e74", "\u6628\u5e74") },
        quarter: { f: "{0} \u56db\u534a\u671f\u5f8c", p: "{0} \u56db\u534a\u671f\u524d", a: makeRtfAuto("\u4eca\u56db\u534a\u671f", "\u7fcc\u56db\u534a\u671f", "\u524d\u56db\u534a\u671f") },
        month: { f: "{0} \u304b\u6708\u5f8c", p: "{0} \u304b\u6708\u524d", a: makeRtfAuto("\u4eca\u6708", "\u6765\u6708", "\u5148\u6708") },
        week: { f: "{0} \u9031\u9593\u5f8c", p: "{0} \u9031\u9593\u524d", a: makeRtfAuto("\u4eca\u9031", "\u6765\u9031", "\u5148\u9031") },
        day: { f: "{0} \u65e5\u5f8c", p: "{0} \u65e5\u524d", a: makeRtfAuto("\u4eca\u65e5", "\u660e\u65e5", "\u6628\u65e5", "\u660e\u5f8c\u65e5", "\u4e00\u6628\u65e5") },
        hour: { f: "{0} \u6642\u9593\u5f8c", p: "{0} \u6642\u9593\u524d", a: makeRtfAuto("1 \u6642\u9593\u4ee5\u5185") },
        minute: { f: "{0} \u5206\u5f8c", p: "{0} \u5206\u524d", a: makeRtfAuto("1 \u5206\u4ee5\u5185") },
        second: { f: "{0} \u79d2\u5f8c", p: "{0} \u79d2\u524d", a: makeRtfAuto("\u4eca") },
      },
      short: {},
      narrow: {
        year: { f: "{0}\u5e74\u5f8c", p: "{0}\u5e74\u524d", a: makeRtfAuto("\u4eca\u5e74", "\u6765\u5e74", "\u6628\u5e74") },
        quarter: { f: "{0}\u56db\u534a\u671f\u5f8c", p: "{0}\u56db\u534a\u671f\u524d", a: makeRtfAuto("\u4eca\u56db\u534a\u671f", "\u7fcc\u56db\u534a\u671f", "\u524d\u56db\u534a\u671f") },
        month: { f: "{0}\u304b\u6708\u5f8c", p: "{0}\u304b\u6708\u524d", a: makeRtfAuto("\u4eca\u6708", "\u6765\u6708", "\u5148\u6708") },
        week: { f: "{0}\u9031\u9593\u5f8c", p: "{0}\u9031\u9593\u524d", a: makeRtfAuto("\u4eca\u9031", "\u6765\u9031", "\u5148\u9031") },
        day: { f: "{0}\u65e5\u5f8c", p: "{0}\u65e5\u524d", a: makeRtfAuto("\u4eca\u65e5", "\u660e\u65e5", "\u6628\u65e5", "\u660e\u5f8c\u65e5", "\u4e00\u6628\u65e5") },
        hour: { f: "{0}\u6642\u9593\u5f8c", p: "{0}\u6642\u9593\u524d", a: makeRtfAuto("1 \u6642\u9593\u4ee5\u5185") },
        minute: { f: "{0}\u5206\u5f8c", p: "{0}\u5206\u524d", a: makeRtfAuto("1 \u5206\u4ee5\u5185") },
        second: { f: "{0}\u79d2\u5f8c", p: "{0}\u79d2\u524d", a: makeRtfAuto("\u4eca") },
      },
    },
    de: {
      long: {
        year: { f: ["in {0} Jahr", "in {0} Jahren"], p: ["vor {0} Jahr", "vor {0} Jahren"], a: makeRtfAuto("dieses Jahr", "n\u00e4chstes Jahr", "letztes Jahr") },
        quarter: { f: ["in {0} Quartal", "in {0} Quartalen"], p: ["vor {0} Quartal", "vor {0} Quartalen"], a: makeRtfAuto("dieses Quartal", "n\u00e4chstes Quartal", "letztes Quartal") },
        month: { f: ["in {0} Monat", "in {0} Monaten"], p: ["vor {0} Monat", "vor {0} Monaten"], a: makeRtfAuto("diesen Monat", "n\u00e4chsten Monat", "letzten Monat") },
        week: { f: ["in {0} Woche", "in {0} Wochen"], p: ["vor {0} Woche", "vor {0} Wochen"], a: makeRtfAuto("diese Woche", "n\u00e4chste Woche", "letzte Woche") },
        day: { f: ["in {0} Tag", "in {0} Tagen"], p: ["vor {0} Tag", "vor {0} Tagen"], a: makeRtfAuto("heute", "morgen", "gestern", "\u00fcbermorgen", "vorgestern") },
        hour: { f: ["in {0} Stunde", "in {0} Stunden"], p: ["vor {0} Stunde", "vor {0} Stunden"], a: makeRtfAuto("in dieser Stunde") },
        minute: { f: ["in {0} Minute", "in {0} Minuten"], p: ["vor {0} Minute", "vor {0} Minuten"], a: makeRtfAuto("in dieser Minute") },
        second: { f: ["in {0} Sekunde", "in {0} Sekunden"], p: ["vor {0} Sekunde", "vor {0} Sekunden"], a: makeRtfAuto("jetzt") },
      },
      short: {
        quarter: { f: "in {0} Quart.", p: "vor {0} Quart.", a: makeRtfAuto("dieses Quartal", "n\u00e4chstes Quartal", "letztes Quartal") },
        month: { f: ["in {0} Monat", "in {0} Monaten"], p: ["vor {0} Monat", "vor {0}\u00a0Monaten"], a: makeRtfAuto("diesen Monat", "n\u00e4chsten Monat", "letzten Monat") },
        hour: { f: "in {0} Std.", p: "vor {0} Std.", a: makeRtfAuto("in dieser Stunde") },
        minute: { f: "in {0} Min.", p: "vor {0} Min.", a: makeRtfAuto("in dieser Minute") },
        second: { f: "in {0} Sek.", p: "vor {0} Sek.", a: makeRtfAuto("jetzt") },
      },
      narrow: {
        quarter: { f: "in {0} Q", p: "vor {0} Q", a: makeRtfAuto("dieses Quartal", "n\u00e4chstes Quartal", "letztes Quartal") },
        month: { f: ["in {0} Monat", "in {0} Monaten"], p: ["vor {0}\u00a0Monat", "vor {0} Monaten"], a: makeRtfAuto("diesen Monat", "n\u00e4chsten Monat", "letzten Monat") },
        week: { f: "in {0} Wo.", p: "vor {0} Wo.", a: makeRtfAuto("diese Woche", "n\u00e4chste Woche", "letzte Woche") },
        hour: { f: "in {0} Std.", p: "vor {0} Std.", a: makeRtfAuto("in dieser Stunde") },
        minute: { f: "in {0} m", p: "vor {0} m", a: makeRtfAuto("in dieser Minute") },
        second: { f: "in {0} s", p: "vor {0} s", a: makeRtfAuto("jetzt") },
      },
    },
    fr: {
      long: {
        year: { f: ["dans {0} an", "dans {0} ans"], p: ["il y a {0} an", "il y a {0} ans"], a: makeRtfAuto("cette ann\u00e9e", "l\u2019ann\u00e9e prochaine", "l\u2019ann\u00e9e derni\u00e8re") },
        quarter: { f: ["dans {0} trimestre", "dans {0} trimestres"], p: ["il y a {0} trimestre", "il y a {0} trimestres"], a: makeRtfAuto("ce trimestre", "le trimestre prochain", "le trimestre dernier") },
        month: { f: "dans {0} mois", p: "il y a {0} mois", a: makeRtfAuto("ce mois-ci", "le mois prochain", "le mois dernier") },
        week: { f: ["dans {0} semaine", "dans {0} semaines"], p: ["il y a {0} semaine", "il y a {0} semaines"], a: makeRtfAuto("cette semaine", "la semaine prochaine", "la semaine derni\u00e8re") },
        day: { f: ["dans {0} jour", "dans {0} jours"], p: ["il y a {0} jour", "il y a {0} jours"], a: makeRtfAuto("aujourd\u2019hui", "demain", "hier", "apr\u00e8s-demain", "avant-hier") },
        hour: { f: ["dans {0} heure", "dans {0} heures"], p: ["il y a {0} heure", "il y a {0} heures"], a: makeRtfAuto("cette heure-ci") },
        minute: { f: ["dans {0} minute", "dans {0} minutes"], p: ["il y a {0} minute", "il y a {0} minutes"], a: makeRtfAuto("cette minute-ci") },
        second: { f: ["dans {0} seconde", "dans {0} secondes"], p: ["il y a {0} seconde", "il y a {0} secondes"], a: makeRtfAuto("maintenant") },
      },
      short: {
        year: { f: "dans {0} a", p: "il y a {0} a", a: makeRtfAuto("cette ann\u00e9e", "l\u2019an prochain", "l\u2019an dernier") },
        quarter: { f: "dans {0} trim.", p: "il y a {0} trim.", a: makeRtfAuto("ce trimestre", "le trimestre prochain", "le trimestre dernier") },
        month: { f: "dans {0} m.", p: "il y a {0} m.", a: makeRtfAuto("ce mois-ci", "le mois prochain", "le mois dernier") },
        week: { f: "dans {0} sem.", p: "il y a {0} sem.", a: makeRtfAuto("cette semaine", "la semaine prochaine", "la semaine derni\u00e8re") },
        day: { f: "dans {0}\u00a0j", p: "il y a {0}\u00a0j", a: makeRtfAuto("aujourd\u2019hui", "demain", "hier", "apr\u00e8s-demain", "avant-hier") },
        hour: { f: "dans {0}\u00a0h", p: "il y a {0}\u00a0h", a: makeRtfAuto("cette heure-ci") },
        minute: { f: "dans {0}\u00a0min", p: "il y a {0}\u00a0min", a: makeRtfAuto("cette minute-ci") },
        second: { f: "dans {0}\u00a0s", p: "il y a {0}\u00a0s", a: makeRtfAuto("maintenant") },
      },
      narrow: {
        year: { f: "+{0} a", p: "-{0} a", a: makeRtfAuto("cette ann\u00e9e", "l\u2019an prochain", "l\u2019an dernier") },
        quarter: { f: "+{0} trim.", p: "-{0} trim.", a: makeRtfAuto("ce trimestre", "le trimestre prochain", "le trimestre dernier") },
        month: { f: "+{0} m.", p: "-{0} m.", a: makeRtfAuto("ce mois-ci", "le mois prochain", "le mois dernier") },
        week: { f: "+{0} sem.", p: "-{0} sem.", a: makeRtfAuto("cette semaine", "la semaine prochaine", "la semaine derni\u00e8re") },
        day: { f: "+{0} j", p: "-{0} j", a: makeRtfAuto("aujourd\u2019hui", "demain", "hier", "apr\u00e8s-demain", "avant-hier") },
        hour: { f: "+{0} h", p: "-{0} h", a: makeRtfAuto("cette heure-ci") },
        minute: { f: "+{0} min", p: "-{0} min", a: makeRtfAuto("cette minute-ci") },
        second: { f: "+{0} s", p: "-{0} s", a: makeRtfAuto("maintenant") },
      },
    },
    es: {
      long: {
        year: { f: ["dentro de {0} a\u00f1o", "dentro de {0} a\u00f1os"], p: ["hace {0} a\u00f1o", "hace {0} a\u00f1os"], a: makeRtfAuto("este a\u00f1o", "el pr\u00f3ximo a\u00f1o", "el a\u00f1o pasado") },
        quarter: { f: ["dentro de {0} trimestre", "dentro de {0} trimestres"], p: ["hace {0} trimestre", "hace {0} trimestres"], a: makeRtfAuto("este trimestre", "el pr\u00f3ximo trimestre", "el trimestre pasado") },
        month: { f: ["dentro de {0} mes", "dentro de {0} meses"], p: ["hace {0} mes", "hace {0} meses"], a: makeRtfAuto("este mes", "el pr\u00f3ximo mes", "el mes pasado") },
        week: { f: ["dentro de {0} semana", "dentro de {0} semanas"], p: ["hace {0} semana", "hace {0} semanas"], a: makeRtfAuto("esta semana", "la pr\u00f3xima semana", "la semana pasada") },
        day: { f: ["dentro de {0} d\u00eda", "dentro de {0} d\u00edas"], p: ["hace {0} d\u00eda", "hace {0} d\u00edas"], a: makeRtfAuto("hoy", "ma\u00f1ana", "ayer", "pasado ma\u00f1ana", "anteayer") },
        hour: { f: ["dentro de {0} hora", "dentro de {0} horas"], p: ["hace {0} hora", "hace {0} horas"], a: makeRtfAuto("esta hora") },
        minute: { f: ["dentro de {0} minuto", "dentro de {0} minutos"], p: ["hace {0} minuto", "hace {0} minutos"], a: makeRtfAuto("este minuto") },
        second: { f: ["dentro de {0} segundo", "dentro de {0} segundos"], p: ["hace {0} segundo", "hace {0} segundos"], a: makeRtfAuto("ahora") },
      },
      short: {
        year: { f: "dentro de {0} a", p: "hace {0} a", a: makeRtfAuto("este a\u00f1o", "el pr\u00f3ximo a\u00f1o", "el a\u00f1o pasado") },
        quarter: { f: "dentro de {0} trim.", p: "hace {0} trim.", a: makeRtfAuto("este trimestre", "el pr\u00f3ximo trimestre", "el trimestre pasado") },
        month: { f: "dentro de {0} m", p: "hace {0} m", a: makeRtfAuto("este mes", "el pr\u00f3ximo mes", "el mes pasado") },
        week: { f: "dentro de {0} sem.", p: "hace {0} sem.", a: makeRtfAuto("esta sem.", "pr\u00f3x. sem.", "sem. ant.") },
        day: { f: "dentro de {0} d", p: "hace {0} d", a: makeRtfAuto("hoy", "ma\u00f1ana", "ayer", "pasado ma\u00f1ana", "anteayer") },
        hour: { f: "dentro de {0} h", p: "hace {0} h", a: makeRtfAuto("esta hora") },
        minute: { f: "dentro de {0} min", p: "hace {0} min", a: makeRtfAuto("este minuto") },
        second: { f: "dentro de {0} s", p: "hace {0} s", a: makeRtfAuto("ahora") },
      },
      narrow: {},
    },
    ko: {
      long: {
        year: { f: "{0}\ub144 \ud6c4", p: "{0}\ub144 \uc804", a: makeRtfAuto("\uc62c\ud574", "\ub0b4\ub144", "\uc791\ub144") },
        quarter: { f: "{0}\ubd84\uae30 \ud6c4", p: "{0}\ubd84\uae30 \uc804", a: makeRtfAuto("\uc774\ubc88 \ubd84\uae30", "\ub2e4\uc74c \ubd84\uae30", "\uc9c0\ub09c \ubd84\uae30") },
        month: { f: "{0}\uac1c\uc6d4 \ud6c4", p: "{0}\uac1c\uc6d4 \uc804", a: makeRtfAuto("\uc774\ubc88 \ub2ec", "\ub2e4\uc74c \ub2ec", "\uc9c0\ub09c\ub2ec") },
        week: { f: "{0}\uc8fc \ud6c4", p: "{0}\uc8fc \uc804", a: makeRtfAuto("\uc774\ubc88 \uc8fc", "\ub2e4\uc74c \uc8fc", "\uc9c0\ub09c\uc8fc") },
        day: { f: "{0}\uc77c \ud6c4", p: "{0}\uc77c \uc804", a: makeRtfAuto("\uc624\ub298", "\ub0b4\uc77c", "\uc5b4\uc81c", "\ubaa8\ub808", "\uadf8\uc800\uaed8") },
        hour: { f: "{0}\uc2dc\uac04 \ud6c4", p: "{0}\uc2dc\uac04 \uc804", a: makeRtfAuto("\ud604\uc7ac \uc2dc\uac04") },
        minute: { f: "{0}\ubd84 \ud6c4", p: "{0}\ubd84 \uc804", a: makeRtfAuto("\ud604\uc7ac \ubd84") },
        second: { f: "{0}\ucd08 \ud6c4", p: "{0}\ucd08 \uc804", a: makeRtfAuto("\uc9c0\uae08") },
      },
      short: {},
      narrow: {},
    },
  };
  RTF_DATA.es.narrow = RTF_DATA.es.short;

  const lookupRtfEntry = (locale, style, unit) => {
    const loc = lookupLocaleTable(RTF_DATA, locale, "en");
    return loc[style]?.[unit] ?? (style === "narrow" ? loc.short?.[unit] : undefined) ?? loc.long[unit];
  };

  install("RelativeTimeFormat", class RelativeTimeFormat {
    #locale;
    #style;
    #numeric;
    #numberingSystem;
    #nf;
    #pr;

    constructor(locales, options) {
      this.#locale = resolveIntlLocale(locales);
      const source = coerceOptions(options);
      readEnumOption(
        source,
        "localeMatcher",
        ["lookup", "best fit"],
        "best fit",
        "Intl.RelativeTimeFormat",
      );
      let numberingSystem = resolveNumberingSystemOption(locales, source);
      this.#numberingSystem = numberingSystem;
      this.#style = readEnumOption(
        source,
        "style",
        ["long", "short", "narrow"],
        "long",
        "Intl.RelativeTimeFormat",
      );
      this.#numeric = readEnumOption(
        source,
        "numeric",
        ["always", "auto"],
        "always",
        "Intl.RelativeTimeFormat",
      );
      this.#nf = new intl.NumberFormat(this.#locale, { numberingSystem });
      this.#pr = new intl.PluralRules(this.#locale);
    }

    get [Symbol.toStringTag]() { return "Intl.RelativeTimeFormat"; }

    #partition(value, unit) {
      const num = +value;
      if (!Number.isFinite(num)) {
        throw new RangeError(
          "Value need to be finite number for Intl.RelativeTimeFormat.prototype.format()",
        );
      }
      const unitText = toStringValue(unit);
      const singular = RTF_UNITS[unitText];
      if (singular === undefined) {
        throw new RangeError(
          `Invalid unit argument for Intl.RelativeTimeFormat.prototype.format() '${unitText}'`,
        );
      }
      const entry = lookupRtfEntry(this.#locale, this.#style, singular);
      if (this.#numeric === "auto" && entry.a !== undefined) {
        const key = String(num === 0 ? 0 : num);
        if (entry.a[key] !== undefined) {
          return [{ type: "literal", value: entry.a[key] }];
        }
      }
      const isPast = num < 0 || Object.is(num, -0);
      const absNum = Math.abs(num);
      const pairOrStr = isPast ? entry.p : entry.f;
      let template;
      if (typeof pairOrStr === "string") {
        template = pairOrStr;
      } else {
        const cat = this.#pr.select(absNum);
        template = cat === "one" ? pairOrStr[0] : pairOrStr[1];
      }
      const numParts = this.#nf.formatToParts(absNum);
      const parts = [];
      const placeholder = template.indexOf("{0}");
      const prefix = template.slice(0, placeholder);
      const suffix = template.slice(placeholder + 3);
      if (prefix !== "") parts.push({ type: "literal", value: prefix });
      for (const part of numParts) {
        parts.push({ type: part.type, value: part.value, unit: singular });
      }
      if (suffix !== "") parts.push({ type: "literal", value: suffix });
      return parts;
    }

    format(value, unit) {
      return this.#partition(value, unit).map((part) => part.value).join("");
    }

    formatToParts(value, unit) {
      return this.#partition(value, unit);
    }

    resolvedOptions() {
      return {
        locale: this.#locale,
        style: this.#style,
        numeric: this.#numeric,
        numberingSystem: this.#numberingSystem,
      };
    }
  });

  install("DurationFormat", class DurationFormat {
    constructor(locales, options) {
      this._locale = locales;
      this._options = options || {};
    }
    format(duration) {
      const style = this._options.style || "short";
      const units = [
        ["years", "yr", "year"], ["months", "mo", "month"], ["weeks", "wk", "week"],
        ["days", "day", "day"], ["hours", "hr", "hour"], ["minutes", "min", "minute"],
        ["seconds", "sec", "second"], ["milliseconds", "ms", "millisecond"],
        ["microseconds", "us", "microsecond"], ["nanoseconds", "ns", "nanosecond"],
      ];
      const output = [];
      for (const [field, shortLabel, longLabel] of units) {
        const value = Number(duration[field] || 0);
        if (!value) continue;
        const label = style === "long"
          ? `${longLabel}${Math.abs(value) === 1 ? "" : "s"}`
          : shortLabel;
        output.push(`${value} ${label}`);
      }
      return output.length ? output.join(", ") : "0 sec";
    }
    resolvedOptions() {
      return { locale: this._locale || "en-US", style: this._options.style || "short" };
    }
  });

  // Exact sorted lists matching Node.js v26.13.1 (ICU 78.3 / CLDR 48.0).
  const UNICODE_TYPE_RE = /^[A-Za-z0-9]{3,8}(?:-[A-Za-z0-9]{3,8})*$/;
  const SUPPORTED_CALENDARS = [
    "buddhist", "chinese", "coptic", "dangi", "ethioaa", "ethiopic",
    "gregory", "hebrew", "indian", "islamic", "islamic-civil",
    "islamic-rgsa", "islamic-tbla", "islamic-umalqura", "iso8601",
    "japanese", "persian", "roc",
  ];
  const SUPPORTED_CALENDARS_SET = new Set(SUPPORTED_CALENDARS);
  const CALENDAR_ALIASES = {
    islamicc: "islamic-civil",
    "ethiopic-amete-alem": "ethioaa",
  };
  const SUPPORTED_COLLATIONS = [
    "compat", "dict", "emoji", "eor", "phonebk", "phonetic",
    "pinyin", "searchjl", "stroke", "trad", "unihan", "zhuyin",
  ];
  const SUPPORTED_CURRENCIES = [
    "AED", "AFN", "ALL", "AMD", "ANG", "AOA", "ARS", "AUD", "AWG", "AZN",
    "BAM", "BBD", "BDT", "BGN", "BHD", "BIF", "BMD", "BND", "BOB", "BRL",
    "BSD", "BTN", "BWP", "BYN", "BZD", "CAD", "CDF", "CHF", "CLP", "CNY",
    "COP", "CRC", "CUC", "CUP", "CVE", "CZK", "DJF", "DKK", "DOP", "DZD",
    "EGP", "ERN", "ETB", "EUR", "FJD", "FKP", "GBP", "GEL", "GHS", "GIP",
    "GMD", "GNF", "GTQ", "GYD", "HKD", "HNL", "HRK", "HTG", "HUF", "IDR",
    "ILS", "INR", "IQD", "IRR", "ISK", "JMD", "JOD", "JPY", "KES", "KGS",
    "KHR", "KMF", "KPW", "KRW", "KWD", "KYD", "KZT", "LAK", "LBP", "LKR",
    "LRD", "LSL", "LYD", "MAD", "MDL", "MGA", "MKD", "MMK", "MNT", "MOP",
    "MRU", "MUR", "MVR", "MWK", "MXN", "MYR", "MZN", "NAD", "NGN", "NIO",
    "NOK", "NPR", "NZD", "OMR", "PAB", "PEN", "PGK", "PHP", "PKR", "PLN",
    "PYG", "QAR", "RON", "RSD", "RUB", "RWF", "SAR", "SBD", "SCR", "SDG",
    "SEK", "SGD", "SHP", "SLE", "SLL", "SOS", "SRD", "SSP", "STN", "SVC",
    "SYP", "SZL", "THB", "TJS", "TMT", "TND", "TOP", "TRY", "TTD", "TWD",
    "TZS", "UAH", "UGX", "USD", "UYU", "UZS", "VES", "VND", "VUV", "WST",
    "XAF", "XCD", "XCG", "XDR", "XOF", "XPF", "XSU", "YER", "ZAR", "ZMW",
    "ZWG", "ZWL",
  ];
  const SUPPORTED_NUMBERING_SYSTEMS = [
    "adlm", "ahom", "arab", "arabext", "bali", "beng", "bhks", "brah",
    "cakm", "cham", "deva", "diak", "fullwide", "gara", "gong", "gonm",
    "gujr", "gukh", "guru", "hanidec", "hmng", "hmnp", "java", "kali",
    "kawi", "khmr", "knda", "krai", "lana", "lanatham", "laoo", "latn",
    "lepc", "limb", "mathbold", "mathdbl", "mathmono", "mathsanb",
    "mathsans", "mlym", "modi", "mong", "mroo", "mtei", "mymr",
    "mymrepka", "mymrpao", "mymrshan", "mymrtlng", "nagm", "newa",
    "nkoo", "olck", "onao", "orya", "osma", "outlined", "rohg", "saur",
    "segment", "shrd", "sind", "sinh", "sora", "sund", "sunu", "takr",
    "talu", "tamldec", "telu", "thai", "tibt", "tirh", "tnsa", "tols",
    "vaii", "wara", "wcho",
  ];
  const SUPPORTED_NUMBERING_SYSTEMS_SET = new Set(SUPPORTED_NUMBERING_SYSTEMS);
  // ECMA-402 Table 2: Sanctioned single unit identifiers (sorted lexicographically).
  const SANCTIONED_UNITS = [
    "acre", "bit", "byte", "celsius", "centimeter", "day", "degree",
    "fahrenheit", "fluid-ounce", "foot", "gallon", "gigabit", "gigabyte",
    "gram", "hectare", "hour", "inch", "kilobit", "kilobyte", "kilogram",
    "kilometer", "liter", "megabit", "megabyte", "meter", "microsecond",
    "mile", "mile-scandinavian", "milliliter", "millimeter", "millisecond",
    "minute", "month", "nanosecond", "ounce", "percent", "petabyte", "pound",
    "second", "stone", "terabit", "terabyte", "week", "yard", "year",
  ];
  const SANCTIONED_UNITS_SET = new Set(SANCTIONED_UNITS);
  const isWellFormedUnitIdentifier = (unit) => {
    if (SANCTIONED_UNITS_SET.has(unit)) return true;
    const sep = unit.indexOf("-per-");
    if (sep === -1 || unit.indexOf("-per-", sep + 5) !== -1) return false;
    return SANCTIONED_UNITS_SET.has(unit.slice(0, sep)) &&
      SANCTIONED_UNITS_SET.has(unit.slice(sep + 5));
  };
  let supportedTimeZones;
  const getSupportedTimeZones = () => {
    if (supportedTimeZones === undefined) {
      supportedTimeZones = [...new Set(Object.values(getCldr().aliases))]
        .filter((zone) => zone.includes("/") && !zone.startsWith("Etc/"))
        .sort();
    }
    return supportedTimeZones;
  };
  const supportedValuesOf = (key) => {
    const name = toStringValue(key);
    switch (name) {
      case "calendar":
        return SUPPORTED_CALENDARS.slice();
      case "collation":
        return SUPPORTED_COLLATIONS.slice();
      case "currency":
        return SUPPORTED_CURRENCIES.slice();
      case "numberingSystem":
        return SUPPORTED_NUMBERING_SYSTEMS.slice();
      case "timeZone":
        return getSupportedTimeZones().slice();
      case "unit":
        return SANCTIONED_UNITS.slice();
      default:
        throw new RangeError(`Invalid key : ${name}`);
    }
  };

  Object.defineProperty(intl, "getCanonicalLocales", {
    value: (locales) => Array.isArray(locales) ? locales.slice() : (locales ? [locales] : []),
    writable: true, configurable: true,
  });
  Object.defineProperty(intl, "supportedValuesOf", {
    value: supportedValuesOf, writable: true, configurable: true,
  });
  Object.defineProperty(globalThis, "Intl", {
    value: intl, writable: true, configurable: true, enumerable: false,
  });
  module.exports = intl;
})();
