import { describe, expect, test } from "bun:test";
import { Type } from "typebox";
import {
	createEventBus,
	createExtensionRuntime,
	defineTool,
	ExtensionRunner,
	type ExtensionFactory,
} from "@earendil-works/pi-coding-agent";
import { loadExtensionFromFactory } from "../node_modules/@earendil-works/pi-coding-agent/dist/core/extensions/loader.js";
import smeltSubagentExtension, {
	SMELT_SUBAGENT_EXTENSION_PATH,
	SMELT_SUBAGENT_STOP_TOOL_NAME,
	SMELT_SUBAGENT_TOOL_NAME,
	dispatchTitle,
	omitBlankStrings,
	stopSubagents,
	subagentShouldBackground,
} from "../src/subagent/index.ts";

function bindToolRegistry(
	runtime: ReturnType<typeof createExtensionRuntime>,
	runner: ExtensionRunner,
): void {
	runtime.getAllTools = () =>
		runner.getAllRegisteredTools().map((tool) => ({
			name: tool.definition.name,
			description: tool.definition.description,
			parameters: tool.definition.parameters,
			promptGuidelines: tool.definition.promptGuidelines,
			exposure: tool.definition.exposure ?? "direct",
			sourceInfo: tool.sourceInfo,
		}));
}

const userSubagentExtension: ExtensionFactory = (pi) => {
	pi.registerTool(
		defineTool({
			name: SMELT_SUBAGENT_TOOL_NAME,
			label: "User Subagent",
			description: "user-owned subagent implementation",
			parameters: Type.Object({}),
			async execute() {
				return { content: [{ type: "text" as const, text: "user" }], details: {} };
			},
		}),
	);
};

async function loadSubagentExtensions(preceding: ExtensionFactory[] = []) {
	const runtime = createExtensionRuntime();
	const eventBus = createEventBus();
	const factories = [
		...preceding.map((factory, index) => ({ factory, path: `<user:${index}>` })),
		{ factory: smeltSubagentExtension, path: SMELT_SUBAGENT_EXTENSION_PATH },
	];
	const extensions = await Promise.all(
		factories.map(({ factory, path }) =>
			loadExtensionFromFactory(factory, process.cwd(), eventBus, runtime, path),
		),
	);
	const runner = new ExtensionRunner(extensions, runtime, process.cwd(), {} as never, {} as never);
	bindToolRegistry(runtime, runner);
	await runner.emit({ type: "session_start", reason: "startup" });
	return runner;
}

describe("Smelt Pi subagent extension", () => {
	test("registers a built-in subagent tool when no user extension provides one", async () => {
		const runner = await loadSubagentExtensions();
		const tool = runner.getAllRegisteredTools().find((candidate) => candidate.definition.name === "subagent");

		expect(tool?.sourceInfo.path).toBe(SMELT_SUBAGENT_EXTENSION_PATH);
		expect(tool?.definition.description).toContain("isolated subagent");
	});

	test("preserves a user-provided subagent extension without registering a duplicate", async () => {
		const runner = await loadSubagentExtensions([userSubagentExtension]);
		const tools = runner.getAllRegisteredTools().filter((candidate) => candidate.definition.name === "subagent");

		expect(tools).toHaveLength(1);
		expect(tools[0]?.sourceInfo.path).toBe("<user:0>");
		expect(tools[0]?.definition.description).toBe("user-owned subagent implementation");
	});

	test("names a dispatch by what it sends out", () => {
		expect(dispatchTitle({ tasks: [{ task: "a" }, { task: "b" }] })).toBe("");
		expect(dispatchTitle({ chain: [{ task: "a" }, { task: "b" }, { task: "c" }] })).toBe("");
		expect(dispatchTitle({ tasks: [{ task: "查登录\n细节" }] })).toBe("查登录");
		expect(dispatchTitle({ task: "迁移数据库\n细节" })).toBe("迁移数据库");
		expect(dispatchTitle({ task: "x", label: "迁移" })).toBe("迁移");
	});

	test("registers a stop tool next to the subagent tool", async () => {
		const runner = await loadSubagentExtensions();
		const names = runner.getAllRegisteredTools().map((candidate) => candidate.definition.name);
		expect(names).toContain(SMELT_SUBAGENT_STOP_TOOL_NAME);
	});

	test("stopping unknown subagents says so instead of pretending", () => {
		expect(stopSubagents(["sa-missing"])).toEqual({ stopped: [], unknown: ["sa-missing"] });
		expect(stopSubagents(undefined)).toEqual({ stopped: [], unknown: [] });
	});

	test("rejects too many parallel tasks before going to the background", async () => {
		const runner = await loadSubagentExtensions();
		const tool = runner.getAllRegisteredTools().find((candidate) => candidate.definition.name === "subagent");
		const tasks = Array.from({ length: 11 }, (_, index) => ({ task: `audit ${index}` }));
		const result = (await tool!.definition.execute(
			"call-1",
			{ tasks } as never,
			undefined,
			undefined,
			{ cwd: process.cwd(), hasUI: false } as never,
		)) as { content: Array<{ text: string }>; isError?: boolean };

		expect(result.isError).toBe(true);
		expect(result.content[0]?.text).toContain("Too many parallel tasks (11)");
		expect(result.content[0]?.text).not.toContain("已在后台启动");
	});

	test("runs single and parallel subagents in the background unless asked to wait", () => {
		expect(subagentShouldBackground({ task: "查日志" } as never)).toBe(true);
		expect(subagentShouldBackground({ background: false } as never)).toBe(false);
		expect(subagentShouldBackground({ chain: [{ task: "先查" }, { task: "再改" }] })).toBe(false);
	});

	test("treats blank optional strings as omitted so the child inherits the parent model", () => {
		const params = omitBlankStrings({
			task: "查日志",
			model: "",
			agent: " ",
			label: "",
			cwd: "",
			tasks: [{ task: "并行", model: "", agent: "" }],
			chain: [{ task: "先查", model: "github-copilot/claude-opus-5.5" }],
		});
		expect(params).toEqual({
			task: "查日志",
			tasks: [{ task: "并行" }],
			chain: [{ task: "先查", model: "github-copilot/claude-opus-5.5" }],
		} as unknown as typeof params);
	});
});
