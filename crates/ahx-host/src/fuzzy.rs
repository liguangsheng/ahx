//! 模糊匹配：nucleo-matcher 的薄封装，/model 目录与命令补全共用。

use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};

/// 按空白拆词，每个词的字符都要在文本里依次出现；返回命中项的 (下标, 分数)，分数越高越好。
/// 例如 "glm 54" 命中 "compat/glm-5.4"，不命中 "compat/glm-5.3-flash"。空查询全部命中，分数为 0。
pub fn scores<'a>(query: &str, texts: impl IntoIterator<Item = &'a str>) -> Vec<(usize, u32)> {
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buffer = Vec::new();
    texts
        .into_iter()
        .enumerate()
        .filter_map(|(index, text)| {
            let score = pattern.score(Utf32Str::new(text, &mut buffer), &mut matcher)?;
            Some((index, score))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::scores;

    #[test]
    fn matches_all_query_terms_in_order() {
        let found = scores("glm 54", ["compat/glm-5.4", "compat/glm-5.3-flash"]);
        assert_eq!(
            found.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
            [0]
        );
    }

    #[test]
    fn empty_query_matches_every_text() {
        assert_eq!(scores("", ["one", "two"]).len(), 2);
    }
}
