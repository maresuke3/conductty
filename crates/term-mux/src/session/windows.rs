/// Windows にはログインセッション失効で名前解決が壊れる問題がないため常に健全とみなす
pub fn is_session_healthy() -> bool {
    true
}
