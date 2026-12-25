import { readFileSync, realpathSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { compareInventories, count, parseUtc, text, versionIdentity } from './inventories.mjs';
import { checkTransfers, checkUsage } from './transfers.mjs';

const FORMAT = 'kofra-recovery-report/1';
const SECTIONS = ['inventory', 'isolation', 'results', 'timings', 'usage'];

class ReportError extends Error {}

function checkIsolation(isolation, workspaces) {
	const findings = [];
	const flag = (result, problem, detail) =>
		findings.push({ section: 'isolation', result, problem, ...detail });
	const before = isolation?.destination_versions_before;
	if (!count(before)) flag('unknown', 'starting_point_missing');
	else if (before > 0) flag('wrong', 'destination_not_empty', { actual: before });

	const reads = isolation?.cross_workspace_reads;
	const refused = new Set();
	(Array.isArray(reads) ? reads : []).forEach((read, index) => {
		const at = `isolation.cross_workspace_reads[${index}]`;
		if (read?.refused === false) flag('wrong', 'cross_workspace_read_allowed', { at });
		else if (read?.refused === true && text(read.from) && text(read.to) && read.from !== read.to)
			refused.add(JSON.stringify([read.from, read.to]));
		else flag('unknown', 'cross_workspace_read_unclear', { at });
	});
	if (workspaces.length < 2) flag('unknown', 'needs_two_workspaces');
	const untested = workspaces
		.flatMap((from) => workspaces.filter((to) => to !== from).map((to) => [from, to]))
		.filter((pair) => !refused.has(JSON.stringify(pair)));
	if (untested.length) flag('unknown', 'cross_workspace_read_untested', { count: untested.length });
	return findings;
}

function worst(findings) {
	if (findings.some((finding) => finding.result === 'wrong')) return 'wrong';
	return findings.length ? 'unknown' : 'verified';
}

/** Say whether a recovery report proves the restore. Missing evidence is `unknown`, never a pass. */
export function checkReport(report) {
	if (report?.format !== FORMAT) throw new ReportError(`Supply a ${FORMAT} report.`);
	const cutoff = parseUtc(report.cutoff);
	if (cutoff === null) throw new ReportError('Supply the cutoff as a UTC timestamp.');

	const inventory = compareInventories(report.source, report.restored, cutoff);
	// A later version needs no download, but one that was made must bring back the right content.
	const attempts = report.transfers?.attempts;
	const attempted = new Set(Array.isArray(attempts) ? attempts.map(versionIdentity) : []);
	const later = inventory.laterContents.filter((version) =>
		attempted.has(versionIdentity(version))
	);
	const transfers = checkTransfers([...inventory.expectedContents, ...later], report.transfers);
	const findings = [
		...inventory.findings,
		...checkIsolation(report.isolation, inventory.workspaces),
		...transfers.findings,
		...checkUsage(report.usage, transfers.usage)
	];
	return {
		status: worst(findings),
		sections: Object.fromEntries(
			SECTIONS.map((section) => [
				section,
				worst(findings.filter((finding) => finding.section === section))
			])
		),
		versions: inventory.versions,
		grants: inventory.grants,
		objects: transfers.objects,
		figures: transfers.figures,
		restore_usage: transfers.usage,
		findings
	};
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
	try {
		if (process.argv.length > 2)
			throw new ReportError('Use tools/recovery/report.mjs with a report as JSON on stdin.');
		const result = checkReport(JSON.parse(readFileSync(0, 'utf8')));
		console.log(JSON.stringify(result, null, 2));
		if (result.status !== 'verified') process.exitCode = 2;
	} catch (error) {
		console.error(error instanceof ReportError ? error.message : 'The report could not be read.');
		process.exitCode = 1;
	}
}
