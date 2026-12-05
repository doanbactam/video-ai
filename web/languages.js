"use strict";

// Display data from the OpenCreator Apache-2.0 language catalog, commit c3987c1.
const languageOptions = [
  ["zh-cn","简体中文","Chinese (Simplified)"],
  ["zh-tw","繁體中文","Chinese (Traditional)"],
  ["en","English","English"],
  ["ja","日本語","Japanese"],
  ["ko","한국어","Korean"],
  ["es","Español","Spanish"],
  ["fr","Français","French"],
  ["de","Deutsch","German"],
  ["it","Italiano","Italian"],
  ["pt","Português","Portuguese"],
  ["ru","Русский","Russian"],
  ["ar","العربية","Arabic"],
  ["hi","हिन्दी","Hindi"],
  ["id","Bahasa Indonesia","Indonesian"],
  ["ms","Bahasa Melayu","Malay"],
  ["th","ภาษาไทย","Thai"],
  ["vi","Tiếng Việt","Vietnamese"],
  ["fil","Wikang Filipino","Filipino"],
  ["tr","Türkçe","Turkish"],
  ["pl","Polski","Polish"],
  ["nl","Nederlands","Dutch"],
  ["uk","Українська","Ukrainian"],
  ["bn","বাংলা","Bangla"],
  ["he","עברית","Hebrew"],
  ["fa","فارسی","Persian"],
  ["af","Afrikaans","Afrikaans"],
  ["sv","Svenska","Swedish"],
  ["fi","Suomi","Finnish"],
  ["da","Dansk","Danish"],
  ["no","Norsk","Norwegian"],
  ["el","Ελληνικά","Greek"],
  ["hu","Magyar","Hungarian"],
  ["sr","Српски","Serbian"],
  ["hr","Hrvatski","Croatian"],
  ["cs","Čeština","Czech"],
  ["pinyin","拼音","Pinyin"],
  ["sw","Kiswahili","Swahili"],
  ["yo","Èdè Yorùbá","Yoruba"],
  ["ha","Hausa","Hausa"],
  ["am","አማርኛ","Amharic"],
  ["om","Afaan Oromoo","Oromo"],
  ["is","Íslenska","Icelandic"],
  ["lb","Lëtzebuergesch","Luxembourgish"],
  ["ca","Català","Catalan"],
  ["ro","Română","Romanian"],
  ["sk","Slovenčina","Slovak"],
  ["bs","Bosanski","Bosnian"],
  ["mk","Македонски","Macedonian"],
  ["sl","Slovenščina","Slovenian"],
  ["bg","Български","Bulgarian"],
  ["lv","Latviešu","Latvian"],
  ["lt","Lietuvių","Lithuanian"],
  ["et","Eesti","Estonian"],
  ["mt","Malti","Maltese"],
  ["sq","Shqip","Albanian"],
  ["pa","ਪੰਜਾਬੀ","Punjabi"],
  ["jv","ꦧꦱꦗꦮ","Javanese"],
  ["ta","தமிழ்","Tamil"],
  ["ur","اردو","Urdu"],
  ["mr","मराठी","Marathi"],
  ["te","తెలుగు","Telugu"],
  ["ps","پښتو","Pashto"],
  ["ln","Lingála","Lingala"],
  ["ml","മലയാളം","Malayalam"],
  ["cnh","Hakha Chin","Hakha Chin"],
  ["uz","Oʻzbekcha","Uzbek"],
  ["kn","ಕನ್ನಡ","Kannada"],
  ["or","ଓଡ଼ିଆ","Odia"],
  ["ig","Igbo","Igbo"],
  ["zu","isiZulu","Zulu"],
  ["xh","isiXhosa","Xhosa"],
  ["km","ភាសាខ្មែរ","Khmer"],
  ["lo","ພາສາລາວ","Lao"],
  ["ka","ქართული","Georgian"],
  ["hy","Հայերեն","Armenian"],
  ["tg","Тоҷикӣ","Tajik"],
  ["tk","Türkmençe","Turkmen"],
  ["kk","Қазақша","Kazakh"],
  ["ky","Кыргызча","Kyrgyz"],
  ["mn","Монгол хэл","Mongolian"],
  ["gd","Gàidhlig","Scottish Gaelic"],
  ["ga","Gaeilge","Irish"],
  ["cy","Cymraeg","Welsh"],
  ["ba","Башҡортса","Bashkir"],
  ["ceb","Bisaya","Cebuano"],
  ["ilo","Ilokano","Iloko"],
  ["tt","Татарча","Tatar"],
  ["pi","पाऴि","Pali"],
  ["rw","Ikinyarwanda","Kinyarwanda"],
  ["be","Беларуская","Belarusian"],
  ["mg","Malagasy","Malagasy"],
  ["tvl","Te Ggana Tuuvalu","Tuvalu"],
  ["mh","Kajin M̧ajeļ","Marshallese"],
  ["ch","Chamoru","Chamorro"],
  ["sm","Gagana Samoa","Samoan"],
  ["to","Lea faka-Tonga","Tongan"],
  ["mi","Māori","Māori"],
  ["tpi","Tok Pisin","Tok Pisin"],
  ["cv","Чӑвашла","Chuvash"],
  ["kv","Коми кыв","Komi"],
  ["gv","Gaelg","Manx"],
  ["la","Latina","Latin"],
  ["az","Azərbaycanca","Azerbaijani"],
  ["br","Brezhoneg","Breton"],
  ["eu","Euskara","Basque"],
  ["ne","नेपाली","Nepali"],
  ["gl","Galego","Galician"],
  ["si","සිංහල","Sinhala"],
  ["sn","ChiShona","Shona"],
  ["so","Soomaali","Somali"],
  ["oc","Occitan","Occitan"],
  ["sd","سنڌي","Sindhi"],
  ["gu","ગુજરાતી","Gujarati"],
  ["yi","ייִדיש","Yiddish"],
  ["fo","Føroyskt","Faroese"],
  ["ht","Kreyòl ayisyen","Haitian Creole"],
  ["nn","Nynorsk","Norwegian Nynorsk"],
  ["sa","संस्कृतम्","Sanskrit"],
  ["my","မြန်မာဘာသာ","Burmese"],
  ["bo","བོད་སྐད་","Tibetan"],
  ["as","অসমীয়া","Assamese"],
  ["haw","ʻŌlelo Hawaiʻi","Hawaiian"],
  ["su","Basa Sunda","Sundanese"],
  ["yue","粵語","Cantonese"]
];

(() => {
  const source = document.getElementById("source");
  const target = document.getElementById("target");
  const existingSource = new Set(Array.from(source.options, option => option.value));
  const existingTarget = new Set(Array.from(target.options, option => option.value));
  const sourceGroup = document.createElement("optgroup");
  const targetGroup = document.createElement("optgroup");
  sourceGroup.label = "Ngôn ngữ khác";
  targetGroup.label = "Ngôn ngữ khác";
  const displayNames = new Intl.DisplayNames(["vi"], { type: "language", fallback: "none" });
  const viName = ([code, native, english]) => {
    if (code === "pinyin") return "Tiếng Trung · Pinyin";
    const localized = displayNames.of(code) || english;
    return native.toLowerCase() === localized.toLowerCase() ? localized : localized + " · " + native;
  };
  for (const language of languageOptions.toSorted((a, b) => viName(a).localeCompare(viName(b), "vi"))) {
    const [code, , english] = language;
    const label = viName(language) + " (" + code + ")";
    if (code !== "pinyin" && !existingSource.has(code)) sourceGroup.append(new Option(label, code));
    const targetName = code === "pinyin" ? code : english;
    if (!existingTarget.has(targetName)) targetGroup.append(new Option(label, targetName));
  }
  source.insertBefore(sourceGroup, source.querySelector('option[value="custom"]'));
  target.insertBefore(targetGroup, target.querySelector('option[value="custom"]'));
})();
