pub(crate) struct SlashCommandEntry {
    pub name: String,
    pub description: String,
    pub input_hint: Option<String>,
    pub meta: serde_json::Map<String, serde_json::Value>,
}
