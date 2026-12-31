//! The texts of the window in the languages other than English and Spanish, which are in the code
//! that shows them (see [`crate::says::t`]). Each file is a table sorted by the English text; the
//! gaps in braces keep their name and go where the language wants them.
//!
//! These translations are automatic. To correct one, change it in its file and run the tests; if
//! it is Japanese, Korean or Chinese, also `tools/subset_language_fonts.py`.

use snail_ui::Language;

macro_rules! languages {
    ($($variant:ident => $module:ident,)*) => {
        $(mod $module;)*

        /// The table of a language; empty for those written in the code.
        const fn table(language: Language) -> &'static [(&'static str, &'static str)] {
            match language {
                Language::English | Language::Spanish => &[],
                $(Language::$variant => $module::TEXTS,)*
            }
        }
    };
}

languages! {
    Afrikaans => af,
    Indonesian => id,
    Malay => ms,
    Catalan => ca,
    Czech => cs,
    Danish => da,
    German => de,
    Estonian => et,
    Filipino => fil,
    French => fr,
    Croatian => hr,
    Italian => it,
    Latvian => lv,
    Lithuanian => lt,
    Hungarian => hu,
    Dutch => nl,
    Norwegian => nb,
    Polish => pl,
    PortugueseBrazil => pt_br,
    PortuguesePortugal => pt_pt,
    Romanian => ro,
    Slovak => sk,
    Finnish => fi,
    Swedish => sv,
    Vietnamese => vi,
    Turkish => tr,
    Greek => el,
    Bulgarian => bg,
    Russian => ru,
    Ukrainian => uk,
    Japanese => ja,
    Korean => ko,
    ChineseSimplified => zh_hans,
    ChineseTraditional => zh_hant,
}

/// `text`, in English, as `language` says it.
pub fn translated(language: Language, text: &str) -> Option<&'static str> {
    let table = table(language);
    let at = table
        .binary_search_by(|(english, _)| (*english).cmp(text))
        .ok()?;
    Some(table[at].1)
}

/// Whether `words` are the end of a text of some language, as opposed to a text cut with «…».
#[cfg(test)]
pub fn ends_a_text(words: &str) -> bool {
    Language::ALL
        .into_iter()
        .flat_map(|language| table(language).iter())
        .any(|(english, text)| english.ends_with(words) || text.ends_with(words))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names in braces of a text, in order.
    fn gaps(text: &str) -> Vec<&str> {
        let mut gaps: Vec<&str> = text
            .split('{')
            .skip(1)
            .filter_map(|rest| rest.split('}').next())
            .collect();
        gaps.sort_unstable();
        gaps
    }

    #[test]
    fn every_table_is_sorted_and_has_the_same_texts_with_the_same_gaps() {
        let all: Vec<&str> = table(Language::French).iter().map(|(en, _)| *en).collect();
        assert!(all.len() > 200);
        for language in Language::ALL {
            if matches!(language, Language::English | Language::Spanish) {
                continue;
            }
            let table = table(language);
            assert!(
                table.windows(2).all(|two| two[0].0 < two[1].0),
                "{language:?}"
            );
            let own: Vec<&str> = table.iter().map(|(en, _)| *en).collect();
            assert_eq!(own, all, "{language:?}");
            for (english, text) in table {
                assert_eq!(gaps(english), gaps(text), "{language:?}: {text}");
                let after = |text: &str| text.starts_with(' ');
                let joined = matches!(
                    language,
                    Language::Japanese | Language::ChineseSimplified | Language::ChineseTraditional
                );
                assert!(
                    joined || after(english) == after(text),
                    "{language:?}: {text}"
                );
            }
        }
    }

    #[test]
    fn what_is_not_there_stays_in_english() {
        assert_eq!(translated(Language::French, "never said"), None);
        assert_eq!(translated(Language::Spanish, "Language"), None);
    }
}
