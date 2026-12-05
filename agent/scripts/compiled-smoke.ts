/**
 * 编译出来的 smelt-agent 必须在没有 node_modules 的目录里走完 RPC 握手。
 * 用法：bun agent/scripts/compiled-smoke.ts <path-to-smelt-agent>
 */
import { spawn } from "node:child_process";
import { mkdtempSync, copyFileSync, rmSync, mkdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, dirname } from "node:path";
import { createInterface } from "node:readline";
import pkg from "../package.json" with { type: "json" };

const source = process.argv[2];
if (!source) {
	console.error("用法：bun agent/scripts/compiled-smoke.ts <smelt-agent>");
	process.exit(2);
}

const dir = mkdtempSync(join(tmpdir(), "smelt-agent-smoke-"));

// Windows 上子进程退出后，它的可执行文件和工作目录还要占一会儿才放开，紧跟着删会 EBUSY/EPERM。
// 隔 200ms 重试，2 秒后仍删不掉只提示、不抛：删不掉临时目录不算冒烟失败，失败路径上抛了还会盖掉真正的原因。
function removeDir() {
	for (let attempt = 1; ; attempt++) {
		try {
			rmSync(dir, { recursive: true, force: true });
			return;
		} catch (error) {
			if (attempt >= 10) {
				console.warn(`临时目录没删掉，留给系统清理：${dir}（${error instanceof Error ? error.message : String(error)}）`);
				return;
			}
			Bun.sleepSync(200);
		}
	}
}

const agentDir = join(dir, "agent");
const extensionDir = join(agentDir, "extensions");
mkdirSync(extensionDir, { recursive: true });
writeFileSync(
	join(extensionDir, "smoke-command.ts"),
	`export default function smokeCommand(pi) {
  pi.registerCommand("smelt-smoke-command", {
    description: "compiled smoke",
    handler: async () => {},
  });
}
`,
);
// 沿用原文件名：Windows 上没有 .exe 后缀的文件起不了进程。
const binary = join(dir, basename(source));
copyFileSync(source, binary);
copyFileSync(join(dirname(source), "photon_rs_bg.wasm"), join(dir, "photon_rs_bg.wasm"));
const { chmodSync } = await import("node:fs");
chmodSync(binary, 0o755);

// Apple 芯片上编 Intel 版时，冒烟由 x86_64 的 Bun 跑、起的也是 x86_64 程序，都在 Rosetta 下。Rosetta 第一次
// 运行一个文件要先整体翻译，按文件缓存，上面刚复制出来的这份就得重来：本机 22 到 25 秒，GitHub 的机器上
// 30 秒还不够（2026-12-05）。先不限时起一次让它翻译完，后面各项的超时只算程序自己。
if (process.platform === "darwin" && process.arch === "x64") {
	const started = performance.now();
	Bun.spawnSync([binary, "acp-claude", "--version"], { cwd: dir });
	console.log(`x86_64 程序第一次运行 ${((performance.now() - started) / 1000).toFixed(1)}s`);
}

// 编进来的适配器要真的能从 bunfs 里加载。`--version` 在两个适配器里都先于拉起 CLI 返回，
// 不需要本机装 claude / codex。
for (const [subcommand, name] of [
	["acp-claude", "@agentclientprotocol/claude-agent-acp"],
	["acp-codex", "@agentclientprotocol/codex-acp"],
] as const) {
	const expected = pkg.dependencies[name];
	const result = Bun.spawnSync([binary, subcommand, "--version"], { cwd: dir, timeout: 30_000 });
	const output = `${result.stdout.toString()}${result.stderr.toString()}`;
	if (result.exitCode !== 0 || !output.includes(expected)) {
		console.error(`${subcommand} --version 应输出 ${expected}，退出码 ${result.exitCode}：${output}`);
		removeDir();
		process.exit(1);
	}
}

// 编进来的 MCP 服务器要真的能从 bunfs 里起来、走完 MCP 握手并列出工具。参数照预设写的来；列工具
// 不需要浏览器或扩展在线。
async function mcpServerTools(server: string, serverArgs: string[]): Promise<number> {
	const child = spawn(binary, ["mcp-server", server, ...serverArgs], {
		cwd: dir,
		env: { ...process.env, PATH: process.env.PATH ?? "" },
		stdio: ["pipe", "pipe", "pipe"],
	});
	let output = "";
	child.stderr.setEncoding("utf8").on("data", (chunk: string) => {
		output += chunk;
	});
	try {
		return await new Promise<number>((resolve, reject) => {
			const timer = setTimeout(() => reject(new Error("30 秒内没有列出工具")), 30_000);
			child.on("error", (error) => reject(error));
			child.on("exit", (code) => reject(new Error(`提前退出（${code}）`)));
			createInterface({ input: child.stdout }).on("line", (line) => {
				let message: { id?: number; result?: { tools?: unknown[] }; error?: unknown };
				try {
					message = JSON.parse(line);
				} catch {
					return;
				}
				if (message.error) {
					clearTimeout(timer);
					reject(new Error(JSON.stringify(message.error)));
				} else if (message.id === 1) {
					child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" })}\n`);
					child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list" })}\n`);
				} else if (message.id === 2) {
					clearTimeout(timer);
					resolve(message.result?.tools?.length ?? 0);
				}
			});
			child.stdin.write(
				`${JSON.stringify({
					jsonrpc: "2.0",
					id: 1,
					method: "initialize",
					params: {
						protocolVersion: "2025-06-18",
						capabilities: {},
						clientInfo: { name: "smelt-agent-smoke", version: "0" },
					},
				})}\n`,
			);
		});
	} catch (error) {
		throw new Error(`mcp-server ${server}：${error instanceof Error ? error.message : String(error)}\n${output.slice(-2000)}`);
	} finally {
		child.removeAllListeners("exit");
		child.kill("SIGKILL");
	}
}

for (const [server, serverArgs] of [
	["browser-mcp", []],
	["playwright", ["--extension"]],
] as const) {
	try {
		const tools = await mcpServerTools(server, [...serverArgs]);
		if (tools === 0) throw new Error(`mcp-server ${server} 没有列出工具`);
		console.log(`mcp-server ${server}: ${tools} tools`);
	} catch (error) {
		console.error(error instanceof Error ? error.message : String(error));
		removeDir();
		process.exit(1);
	}
}

const probe = spawn(binary, [], {
	cwd: dir,
	env: { ...process.env, SMELT_AGENT_PROBE_WORKERS: "1", PI_CODING_AGENT_DIR: agentDir },
	stdio: ["ignore", "pipe", "pipe"],
});
const probeResult = await new Promise<{ text: string; code: number | null }>((resolve) => {
	let text = "";
	const timer = setTimeout(() => {
		probe.kill("SIGKILL");
	}, 30_000);
	probe.stdout.setEncoding("utf8");
	probe.stderr.setEncoding("utf8");
	probe.stdout.on("data", (chunk: string) => {
		text += chunk;
	});
	probe.stderr.on("data", (chunk: string) => {
		text += chunk;
	});
	// 起不来时只有 error 没有 exit；不接住它，这个 Promise 永远不落地，发版作业就挂到超时。
	probe.on("error", (error) => {
		clearTimeout(timer);
		resolve({ text: `${text}${error.message}\n`, code: null });
	});
	probe.on("exit", (code) => {
		clearTimeout(timer);
		resolve({ text, code });
	});
});
if (
	probeResult.code !== 0 ||
	!probeResult.text.includes("image-resize-worker.js ok") ||
	!probeResult.text.includes("codemode/worker.js ok")
) {
	console.error(probeResult.text);
	removeDir();
	process.exit(1);
}

const child = spawn(binary, ["--offline", "--no-approve"], {
	cwd: dir,
	env: {
		...process.env,
		PI_CODING_AGENT_DIR: agentDir,
		PATH: process.env.PATH ?? "",
		// 守护起 smelt-agent 时一定带这个；不带它会拒绝启动。
		SMELT_PI_PROTOCOL: String(pkg.smeltProtocol),
	},
	stdio: ["pipe", "pipe", "pipe"],
});

const stderr: string[] = [];
child.stderr.setEncoding("utf8");
child.stderr.on("data", (chunk: string) => stderr.push(chunk));

const lines = createInterface({ input: child.stdout });
const pending = new Map<string, (value: Record<string, unknown>) => void>();
const REQUEST_TIMEOUT_MS = 20_000;
let failed = false;

function fail(message: string): never {
	if (failed) process.exit(1);
	failed = true;
	child.kill("SIGKILL");
	console.error(message);
	if (stderr.length) console.error(stderr.join(""));
	removeDir();
	process.exit(1);
}

child.on("error", (error) => fail(`smelt-agent 起不来：${error.message}`));

child.on("exit", (code, signal) => {
	if (failed || pending.size === 0) return;
	const waiting = [...pending.keys()].join(", ");
	fail(`smelt-agent 在请求 ${waiting} 尚未回执时退出（code=${code ?? "null"} signal=${signal ?? "null"}）`);
});

lines.on("line", (line) => {
	let value: Record<string, unknown>;
	try {
		value = JSON.parse(line) as Record<string, unknown>;
	} catch {
		return;
	}
	const id = typeof value.id === "string" ? value.id : "";
	if (value.type === "response" && pending.has(id)) {
		pending.get(id)?.(value);
		pending.delete(id);
	}
});

function request(id: string, command: Record<string, unknown>): Promise<Record<string, unknown>> {
	return new Promise((resolve) => {
		const timer = setTimeout(() => {
			pending.delete(id);
			fail(`请求 ${id} 超过 ${REQUEST_TIMEOUT_MS}ms 没有回执`);
		}, REQUEST_TIMEOUT_MS);
		pending.set(id, (value) => {
			clearTimeout(timer);
			resolve(value);
		});
		child.stdin.write(`${JSON.stringify({ id, ...command })}\n`);
	});
}

const started = performance.now();
const state = await request("smoke-state", { type: "get_state" });
const readyMs = performance.now() - started;
if (state.success !== true) fail(`get_state 失败：${JSON.stringify(state)}`);
const models = await request("smoke-models", { type: "get_available_models" });
if (models.success !== true) fail(`get_available_models 失败：${JSON.stringify(models)}`);
const thinking = await request("smoke-thinking", { type: "get_available_thinking_levels" });
if (thinking.success !== true) fail(`get_available_thinking_levels 失败：${JSON.stringify(thinking)}`);
const commands = await request("smoke-commands", { type: "get_commands" });
if (commands.success !== true) fail(`get_commands 失败：${JSON.stringify(commands)}`);
const commandList = JSON.stringify(commands);
if (!commandList.includes("smelt-smoke-command")) {
	fail(`jiti 扩展命令没有注册：${commandList}`);
}

const seen: string[] = [];
lines.on("line", (line) => seen.push(line));
const prompt = await request("smoke-prompt", {
	type: "prompt",
	message: "reply with the word pong",
	images: [
		{
			type: "image",
			mimeType: "image/png",
			data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
		},
	],
});
const MODULE_MISSING = /cannot find module|MODULE_NOT_FOUND|module not found/i;
const REACHED_MODEL =
	/unauthorized|invalid api key|api key|authentication|ENOTFOUND|ECONNREFUSED|fetch failed|network|offline|401|403/i;
const trail = () => `${JSON.stringify(prompt)}\n${seen.join("\n")}\n${stderr.join("")}`;
// 每来一行输出看一次：缺模块立刻失败，走到模型或网络错误就算通过，20 秒是上限。
await new Promise<void>((resolve) => {
	const timer = setTimeout(done, 20_000);
	function done() {
		clearTimeout(timer);
		lines.off("line", check);
		child.stderr.off("data", check);
		resolve();
	}
	function check() {
		const text = trail();
		if (MODULE_MISSING.test(text)) fail(`懒加载块没有留在 bunfs 里：${text.slice(-2000)}`);
		if (REACHED_MODEL.test(text)) done();
	}
	lines.on("line", check);
	child.stderr.on("data", check);
	check();
});
const trailed = trail();
if (!REACHED_MODEL.test(trailed)) {
	fail(`提示没有走到真实的模型或网络错误：${trailed.slice(-2000)}`);
}

child.kill("SIGTERM");
await new Promise((resolve) => child.once("exit", resolve));
removeDir();
console.log(`smelt-agent RPC get_state ${readyMs.toFixed(1)}ms`);
