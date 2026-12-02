/// 流式事件的模型处理结果：上游在 `message_start` 里声明的模型（改写前，记进用量记录），
/// 以及改写后的事件（不需要改时为 `None`）。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SseModelRewrite {
    pub upstream_model: Option<String>,
    pub rewritten: Option<Vec<u8>>,
}
