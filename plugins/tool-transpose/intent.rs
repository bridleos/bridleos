pub fn matches(request: &str) -> bool {
    let lower = request.trim().to_ascii_lowercase();
    if lower.replace('’', "'").contains("don't")
        || lower.split(|c: char| !c.is_alphabetic()).any(|w| {
            matches!(
                w,
                "not" | "never" | "why" | "explain" | "failed" | "without"
            )
        })
        || lower.starts_with('/')
    {
        return false;
    }
    if ![
        "can ",
        "could ",
        "how do i ",
        "how can i ",
        "add ",
        "build ",
        "create ",
        "find ",
        "please ",
        "i need ",
        "i want ",
        "give ",
        "is there ",
        "transposition",
        REQUEST,
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
    {
        return false;
    }
    request.split(|c: char| !c.is_alphabetic()).any(|word| {
        matches!(
            word.to_ascii_lowercase().as_str(),
            REQUEST | "transposing" | "transposition"
        )
    })
}

pub const REQUEST: &str = "transpose";
