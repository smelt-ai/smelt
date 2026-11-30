//! 记忆列表的智能体引用必须是普通属性，不能被 NSH 的 JSX `ref` 语义改成节点回调。

#[test]
fn memory_section_keeps_the_agent_reference_accessor() {
    let source = include_str!("../../../plugins/agents/nsh/editor.tsx");
    let panel = source
        .split_once("function MemoryTabPanel(")
        .and_then(|(_, tail)| tail.split_once("// ---- 编辑页主视图 ----"))
        .map(|(panel, _)| panel)
        .expect("找到记忆页签");
    assert_eq!(panel.matches("<MemorySection").count(), 2);
    let compiled =
        nsh_bundler::compile_module("editor.tsx", source, &[]).expect("编译智能体编辑页");
    let compiled_panel = compiled
        .split_once("function MemoryTabPanel(")
        .and_then(|(_, tail)| tail.split_once("function AgentEditorView("))
        .map(|(panel, _)| panel)
        .expect("找到编译后的记忆页签");

    assert!(
        !compiled_panel.contains("ref(__nsh_hr)"),
        "智能体引用被编译为节点 ref 回调，记忆操作将取不到智能体"
    );
}
