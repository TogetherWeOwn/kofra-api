/** @type {import("prettier").Config} */
const config = {
	useTabs: true,
	singleQuote: true,
	trailingComma: 'none',
	printWidth: 100,
	overrides: [{ files: '.github/workflows/codex-agent.yml', options: { singleQuote: false } }]
};

export default config;
