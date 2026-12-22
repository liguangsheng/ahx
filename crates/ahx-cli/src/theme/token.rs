//! 主题的颜色槽位，名字与顺序同 Pi 的 `theme-tokens.js`。

macro_rules! tokens {
    ($($variant:ident = $name:literal),* $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum Token { $($variant),* }

        impl Token {
            pub(crate) const ALL: &'static [Token] = &[$(Token::$variant),*];

            /// 主题文件里的键名，例如 `toolSuccessBg`。
            pub(crate) fn name(self) -> &'static str {
                match self { $(Token::$variant => $name),* }
            }
        }
    };
}

tokens! {
    Accent = "accent",
    Border = "border",
    BorderAccent = "borderAccent",
    BorderMuted = "borderMuted",
    Success = "success",
    Error = "error",
    Warning = "warning",
    Muted = "muted",
    Dim = "dim",
    Text = "text",
    ThinkingText = "thinkingText",
    ScrollbarTrack = "scrollbarTrack",
    ScrollbarThumb = "scrollbarThumb",
    SelectedBg = "selectedBg",
    SearchMatchBg = "searchMatchBg",
    SearchMatchText = "searchMatchText",
    UserMessageBg = "userMessageBg",
    UserMessageText = "userMessageText",
    CustomMessageBg = "customMessageBg",
    CustomMessageText = "customMessageText",
    CustomMessageLabel = "customMessageLabel",
    ToolPendingBg = "toolPendingBg",
    ToolSuccessBg = "toolSuccessBg",
    ToolErrorBg = "toolErrorBg",
    ToolTitle = "toolTitle",
    ToolOutput = "toolOutput",
    MdHeading = "mdHeading",
    MdLink = "mdLink",
    MdLinkUrl = "mdLinkUrl",
    MdCode = "mdCode",
    MdCodeBlock = "mdCodeBlock",
    MdCodeBlockBorder = "mdCodeBlockBorder",
    MdQuote = "mdQuote",
    MdQuoteBorder = "mdQuoteBorder",
    MdHr = "mdHr",
    MdListBullet = "mdListBullet",
    ToolDiffAdded = "toolDiffAdded",
    ToolDiffRemoved = "toolDiffRemoved",
    ToolDiffContext = "toolDiffContext",
    SyntaxComment = "syntaxComment",
    SyntaxKeyword = "syntaxKeyword",
    SyntaxFunction = "syntaxFunction",
    SyntaxVariable = "syntaxVariable",
    SyntaxString = "syntaxString",
    SyntaxNumber = "syntaxNumber",
    SyntaxType = "syntaxType",
    SyntaxOperator = "syntaxOperator",
    SyntaxPunctuation = "syntaxPunctuation",
    ThinkingOff = "thinkingOff",
    ThinkingMinimal = "thinkingMinimal",
    ThinkingLow = "thinkingLow",
    ThinkingMedium = "thinkingMedium",
    ThinkingHigh = "thinkingHigh",
    ThinkingXhigh = "thinkingXhigh",
    ThinkingMax = "thinkingMax",
    BashMode = "bashMode",
}

impl Token {
    /// 主题没写时借用的槽位。
    pub(crate) fn fallback(self) -> Option<Token> {
        match self {
            Token::ScrollbarTrack => Some(Token::Muted),
            Token::ScrollbarThumb | Token::SearchMatchText => Some(Token::Text),
            Token::SearchMatchBg => Some(Token::SelectedBg),
            Token::ThinkingMax => Some(Token::ThinkingXhigh),
            _ => None,
        }
    }
}
