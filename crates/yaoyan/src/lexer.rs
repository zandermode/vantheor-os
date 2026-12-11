//! Yaoyan lexer: vernacular Chinese source text to positioned tokens.
//!
//! The surface language is written the way Chinese prose is written: whole
//! words separated by spaces, `。` ending a sentence, `：` opening a block,
//! `「」` around text, `（…）` around a remark, and Chinese numerals for
//! integers. Punctuation and words are the only token classes, so nothing here
//! resembles the punctuation-heavy syntax of other languages.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::compiler::CompileError;

/// The fixed words that carry meaning in the language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Keyword {
    /// `定` — opens a definition sentence.
    Ding,
    /// `为` — the copula of definition and assignment.
    Wei,
    /// `改` — opens an assignment sentence.
    Gai,
    /// `言` — speak one line.
    Yan,
    /// `答` — answer a value.
    Da,
    /// `以` — introduces the values handed to a task.
    Yi,
    /// `倘若` — conditional.
    Tangruo,
    /// `否则` — otherwise.
    Fouze,
    /// `至此` — close a block.
    Zhici,
    /// `但凡` — "whenever", opens a loop.
    Danfan,
    /// `尚` — "still".
    Shang,
    /// `立` — "establish", opens a task definition.
    Li,
    /// `便` — "then".
    Bian,
    /// `反复` — "repeat".
    Fanfu,
    /// `如此` — "thus".
    Ruci,
    /// `需` — "needs these parameters".
    Xu,
    /// `办` — "do".
    Ban,
    /// `毕` — "finished", closes a task definition.
    Bi,
    /// `事` — "matter", the noun in a task definition.
    Shishi,
    /// `外传` — hand a definition to other files.
    Waichuan,
    /// `取` — take a book from a path.
    Qu,
    /// `之` — "of", member access.
    Zhi,
    /// `书` — "book", the module file.
    Shu,
    /// `问` — "ask", the call verb.
    Wen,
    /// `且` — and.
    Qie,
    /// `或` — or.
    Huo,
    /// `非` — not.
    Fei,
    /// `负` — negate.
    Fu,
    /// `加` — add.
    Jia,
    /// `减` — subtract.
    Jian,
    /// `乘` — multiply.
    Cheng,
    /// `除以` — divide.
    Chuyi,
    /// `取余` — remainder.
    Quyu,
    /// `等于` — equal.
    Dengyu,
    /// `不等于` — not equal.
    Budengyu,
    /// `小于` — less than.
    Xiaoyu,
    /// `不大于` — not greater than.
    Budayu,
    /// `大于` — greater than.
    Dayu,
    /// `不小于` — not less than.
    Buxiaoyu,
    /// `未定` — the third truth value.
    Weiding,
    /// `是` — true.
    Shi,
    /// `否` — false.
    Fou,
    /// `位与` — bitwise and.
    BitAnd,
    /// `位或` — bitwise or.
    BitOr,
    /// `位异或` — bitwise exclusive or.
    BitXor,
    /// `左移` — shift bits left.
    Shl,
    /// `右移` — shift bits right, keeping the sign.
    Shr,
    /// `位非` — invert every bit.
    BitNot,
    /// `物` — "thing", opens a record declaration.
    Wu,
    /// `有` — "has these fields".
    You,
    /// `造` — "make", builds a record.
    Zao,
    /// `试` — "try", opens a block whose failure can be caught.
    Shitan,
    /// `失` — "fails", introduces the caught name.
    Shibai,
}

impl Keyword {
    /// The written form, used by diagnostics.
    pub(crate) fn word(self) -> &'static str {
        match self {
            Keyword::Ding => "定",
            Keyword::Wei => "为",
            Keyword::Gai => "改",
            Keyword::Yan => "言",
            Keyword::Da => "答",
            Keyword::Yi => "以",
            Keyword::Tangruo => "倘若",
            Keyword::Fouze => "否则",
            Keyword::Zhici => "至此",
            Keyword::Danfan => "但凡",
            Keyword::Shang => "尚",
            Keyword::Li => "立",
            Keyword::Bian => "便",
            Keyword::Fanfu => "反复",
            Keyword::Ruci => "如此",
            Keyword::Xu => "需",
            Keyword::Ban => "办",
            Keyword::Bi => "毕",
            Keyword::Shishi => "事",
            Keyword::Waichuan => "外传",
            Keyword::Qu => "取",
            Keyword::Zhi => "之",
            Keyword::Shu => "书",
            Keyword::Wen => "问",
            Keyword::Qie => "且",
            Keyword::Huo => "或",
            Keyword::Fei => "非",
            Keyword::Fu => "负",
            Keyword::Jia => "加",
            Keyword::Jian => "减",
            Keyword::Cheng => "乘",
            Keyword::Chuyi => "除以",
            Keyword::Quyu => "取余",
            Keyword::Dengyu => "等于",
            Keyword::Budengyu => "不等于",
            Keyword::Xiaoyu => "小于",
            Keyword::Budayu => "不大于",
            Keyword::Dayu => "大于",
            Keyword::Buxiaoyu => "不小于",
            Keyword::Weiding => "未定",
            Keyword::Shi => "是",
            Keyword::Fou => "否",
            Keyword::BitAnd => "位与",
            Keyword::BitOr => "位或",
            Keyword::BitXor => "位异或",
            Keyword::Shl => "左移",
            Keyword::Shr => "右移",
            Keyword::BitNot => "位非",
            Keyword::Wu => "物",
            Keyword::You => "有",
            Keyword::Zao => "造",
            Keyword::Shitan => "试",
            Keyword::Shibai => "失",
        }
    }
}

/// Public vocabulary query used by editors that colour source text.
pub fn is_keyword(word: &str) -> bool {
    keyword(word).is_some()
}

/// Looks up a whole word in the fixed vocabulary.
pub(crate) fn keyword(word: &str) -> Option<Keyword> {
    Some(match word {
        "定" => Keyword::Ding,
        "为" => Keyword::Wei,
        "改" => Keyword::Gai,
        "言" => Keyword::Yan,
        "答" => Keyword::Da,
        "以" => Keyword::Yi,
        "倘若" => Keyword::Tangruo,
        "否则" => Keyword::Fouze,
        "至此" => Keyword::Zhici,
        "但凡" => Keyword::Danfan,
        "尚" => Keyword::Shang,
        "立" => Keyword::Li,
        "便" => Keyword::Bian,
        "反复" => Keyword::Fanfu,
        "如此" => Keyword::Ruci,
        "需" => Keyword::Xu,
        "办" => Keyword::Ban,
        "毕" => Keyword::Bi,
        "事" => Keyword::Shishi,
        "外传" => Keyword::Waichuan,
        "取" => Keyword::Qu,
        "之" => Keyword::Zhi,
        "书" => Keyword::Shu,
        "问" => Keyword::Wen,
        "且" => Keyword::Qie,
        "或" => Keyword::Huo,
        "非" => Keyword::Fei,
        "负" => Keyword::Fu,
        "加" => Keyword::Jia,
        "减" => Keyword::Jian,
        "乘" => Keyword::Cheng,
        "除以" => Keyword::Chuyi,
        "取余" => Keyword::Quyu,
        "等于" => Keyword::Dengyu,
        "不等于" => Keyword::Budengyu,
        "小于" => Keyword::Xiaoyu,
        "不大于" => Keyword::Budayu,
        "大于" => Keyword::Dayu,
        "不小于" => Keyword::Buxiaoyu,
        "未定" => Keyword::Weiding,
        "是" => Keyword::Shi,
        "否" => Keyword::Fou,
        "位与" => Keyword::BitAnd,
        "位或" => Keyword::BitOr,
        "位异或" => Keyword::BitXor,
        "左移" => Keyword::Shl,
        "右移" => Keyword::Shr,
        "位非" => Keyword::BitNot,
        "物" => Keyword::Wu,
        "有" => Keyword::You,
        "造" => Keyword::Zao,
        "试" => Keyword::Shitan,
        "失" => Keyword::Shibai,
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TokenKind {
    /// A number written with Chinese numerals or ASCII digits.
    Number(String),
    /// The contents of one `「」` pair.
    Text(String),
    /// Any other whole word: a name.
    Name(String),
    /// One of the fixed words.
    Keyword(Keyword),
    /// One of `。` `：` `、` `，`.
    Punct(char),
    /// End of input.
    Eof,
}

#[derive(Clone, Debug)]
pub(crate) struct Token {
    pub kind: TokenKind,
    pub line: usize,
    pub column: usize,
}

pub(crate) fn tokenize(source: &str) -> Result<Vec<Token>, CompileError> {
    // Editors on some platforms prepend a UTF-8 byte order mark; it is not part
    // of the program, so the first word must not absorb it.
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let characters: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut line = 1;
    let mut column = 1;

    while index < characters.len() {
        let character = characters[index];
        let start_line = line;
        let start_column = column;
        if character == '\n' {
            index += 1;
            line += 1;
            column = 1;
            continue;
        }
        if character.is_whitespace() {
            index += 1;
            column += 1;
            continue;
        }
        if character == '（' {
            let mut depth = 1;
            index += 1;
            column += 1;
            while index < characters.len() && depth > 0 {
                match characters[index] {
                    '（' => depth += 1,
                    '）' => depth -= 1,
                    '\n' => {
                        line += 1;
                        column = 0;
                    }
                    _ => {}
                }
                index += 1;
                column += 1;
            }
            if depth > 0 {
                return Err(CompileError::at(
                    start_line,
                    start_column,
                    String::from("注释缺少 `）`"),
                ));
            }
            continue;
        }
        if character == '「' {
            index += 1;
            column += 1;
            let mut text = String::new();
            let mut closed = false;
            while index < characters.len() {
                let inner = characters[index];
                if inner == '」' {
                    index += 1;
                    column += 1;
                    closed = true;
                    break;
                }
                if inner == '\n' {
                    line += 1;
                    column = 0;
                }
                text.push(inner);
                index += 1;
                column += 1;
            }
            if !closed {
                return Err(CompileError::at(
                    start_line,
                    start_column,
                    String::from("文本缺少 `」`"),
                ));
            }
            tokens.push(Token {
                kind: TokenKind::Text(text),
                line: start_line,
                column: start_column,
            });
            continue;
        }
        if matches!(character, '。' | '：' | '、' | '，') {
            tokens.push(Token {
                kind: TokenKind::Punct(character),
                line: start_line,
                column: start_column,
            });
            index += 1;
            column += 1;
            continue;
        }
        if matches!(character, '」' | '）') {
            return Err(CompileError::at(
                start_line,
                start_column,
                format!("多余的 `{character}`"),
            ));
        }
        let start = index;
        while index < characters.len() && !is_separator(characters[index]) {
            index += 1;
            column += 1;
        }
        let word: String = characters[start..index].iter().collect();
        let kind = if is_number(&word) {
            TokenKind::Number(word)
        } else if let Some(keyword) = keyword(&word) {
            TokenKind::Keyword(keyword)
        } else {
            TokenKind::Name(word)
        };
        tokens.push(Token {
            kind,
            line: start_line,
            column: start_column,
        });
    }
    tokens.push(Token {
        kind: TokenKind::Eof,
        line,
        column,
    });
    Ok(tokens)
}

fn is_separator(character: char) -> bool {
    character.is_whitespace()
        || matches!(
            character,
            '。' | '：' | '、' | '，' | '「' | '」' | '（' | '）'
        )
}

fn is_number(word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    if word.bytes().all(|byte| byte.is_ascii_digit()) {
        return true;
    }
    word.chars().all(|character| {
        matches!(
            character,
            '零' | '〇'
                | '一'
                | '二'
                | '两'
                | '三'
                | '四'
                | '五'
                | '六'
                | '七'
                | '八'
                | '九'
                | '十'
                | '百'
                | '千'
                | '万'
                | '亿'
        )
    })
}
