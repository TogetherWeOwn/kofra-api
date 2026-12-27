const VERSION_ID = ['workspace', 'bucket', 'key', 'version_id'];
const GRANT_ID = ['workspace', 'key_id', 'bucket'];

export const text = (value) => typeof value === 'string' && value.length > 0;
export const count = (value) => Number.isSafeInteger(value) && value >= 0;
export const digest = (value) => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);

const identity = (row, fields) =>
	fields.every((field) => text(row?.[field]))
		? JSON.stringify(fields.map((field) => row[field]))
		: null;
export const versionIdentity = (row) => identity(row, VERSION_ID);

export function parseUtc(value) {
	if (!text(value)) return null;
	const match = /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})(?:\.(\d{1,3}))?Z$/.exec(value);
	if (!match) return null;
	const time = Date.parse(value);
	const canonical = `${match[1]}.${(match[2] ?? '').padEnd(3, '0')}Z`;
	return Number.isFinite(time) && new Date(time).toISOString() === canonical ? time : null;
}

function readableVersion(row) {
	if (typeof row.delete_marker !== 'boolean' || typeof row.is_latest !== 'boolean') return false;
	return row.delete_marker
		? row.size === null && row.sha256 === null
		: count(row.size) && digest(row.sha256);
}

function readableGrant(row, created) {
	const changed = parseUtc(row.changed_at);
	const revoked = row.revoked_at === null ? Infinity : parseUtc(row.revoked_at);
	return (
		['read', 'read_write'].includes(row.access) &&
		changed !== null &&
		changed >= created &&
		revoked !== null &&
		revoked >= created
	);
}

const KINDS = {
	versions: {
		name: 'version',
		id: VERSION_ID,
		dates: ['created_at'],
		readable: readableVersion
	},
	grants: {
		name: 'grant',
		id: GRANT_ID,
		dates: ['created_at', 'changed_at', 'revoked_at'],
		readable: readableGrant
	}
};

function readListing(side, inventory, kind, cutoff, flag) {
	const { name, id, dates, readable } = KINDS[kind];
	const at = `${side}.${kind}`;
	const rows = new Map();
	const list = inventory?.[kind];
	if (!Array.isArray(list)) {
		flag('unknown', 'listing_missing', { at });
		return { rows, whole: false };
	}
	let whole = true;
	const takenAt = parseUtc(inventory.taken_at);
	if (takenAt === null || takenAt < cutoff) {
		flag('unknown', 'listing_before_cutoff', { at });
		whole = false;
	}
	const total = inventory.totals?.[kind];
	if (!count(total)) {
		flag('unknown', 'total_missing', { at });
		whole = false;
	} else if (total !== list.length) {
		flag('wrong', 'total_differs', { at, expected: total, actual: list.length });
		whole = false;
	}
	list.forEach((row, index) => {
		const rowAt = `${at}[${index}]`;
		const key = identity(row, id);
		const created = parseUtc(row?.created_at);
		const valid = key !== null && created !== null && readable(row, created);
		if (!valid) flag('unknown', `${name}_unreadable`, { at: rowAt });
		// A list cannot hold what happened after it was taken, so nothing says when this row is from.
		else if (takenAt !== null && dates.some((field) => parseUtc(row[field]) > takenAt))
			flag('unknown', `${name}_after_listing`, { at: rowAt });
		if (key === null) whole = false;
		else if (rows.has(key)) flag('wrong', `${name}_repeated`, { at: rowAt });
		else rows.set(key, { row, at: rowAt, valid, created, after: valid && created > cutoff });
	});
	return { rows, whole };
}

function sameVersion(source, restored) {
	return ['size', 'sha256', 'delete_marker'].filter(
		(field) => source.row[field] !== restored.row[field]
	);
}

// A grant holds one row that is changed in place, so a later change hides the access at the cutoff.
function accessAt(entry, cutoff) {
	if (!entry || entry.after) return 'none';
	if (entry.row.revoked_at !== null && parseUtc(entry.row.revoked_at) <= cutoff) return 'none';
	return parseUtc(entry.row.changed_at) > cutoff ? null : entry.row.access;
}

// `is_latest` describes the moment of the source list. Once a key has a later version, only the
// creation times can say which version was the latest at the cutoff, and equal times cannot.
function latestAt(entries) {
	const before = entries.filter((entry) => !entry.after);
	const newest = before.reduce((latest, entry) => Math.max(latest, entry.created), -Infinity);
	const candidates = before.filter((entry) =>
		before.length < entries.length ? entry.created === newest : entry.row.is_latest
	);
	return candidates.length === 1 ? candidates[0].row.version_id : null;
}

// With the same rows on both sides, no write explains why another version is now the latest.
function staleLatest(source, restored) {
	const latest = new Map(source.map(({ row }) => [row.version_id, row.is_latest]));
	return source.length === restored.length &&
		restored.every(({ row }) => latest.has(row.version_id))
		? restored.find(({ row }) => row.is_latest !== latest.get(row.version_id))
		: undefined;
}

// Creation times cannot order two versions written together. Only the source's own latest can.
function tiedLatest(source, restored, served) {
	const latest = source.filter(({ row }) => row.is_latest);
	if (latest.length === 1 && latest[0].row.version_id === served.row.version_id) return false;
	return restored.some((entry) => entry !== served && entry.created === served.created);
}

function byObject(rows) {
	return Map.groupBy(rows.values(), ({ row }) =>
		JSON.stringify([row.workspace, row.bucket, row.key])
	);
}

function compareLatest(source, restored, flag) {
	const copies = byObject(restored.rows);
	for (const [object, entries] of byObject(source.rows)) {
		const copy = copies.get(object);
		if (!copy || [...entries, ...copy].some((entry) => !entry.valid)) continue;
		const later = entries.some((entry) => entry.after);
		const stale = later && staleLatest(entries, copy);
		if (stale) {
			flag('wrong', 'latest_differs', { at: stale.at });
			continue;
		}
		const written = entries.some((entry) => !entry.after);
		const expected = written ? latestAt(entries) : undefined;
		if (expected === null) flag('unknown', 'latest_unclear', { at: entries[0].at });
		const latest = copy.filter((entry) => entry.row.is_latest);
		if (latest.length !== 1) flag('unknown', 'latest_unclear', { at: copy[0].at });
		if (expected === null || latest.length !== 1) continue;

		// A restore can stop at the cutoff or after some later writes. Either way the latest version
		// is the one at the cutoff or the newest one that came back.
		const [served] = latest;
		if (served.row.version_id === expected) continue;
		const partial = copy.some((entry) => entry.after);
		if (partial && copy.every((entry) => entry.created <= served.created)) {
			if (tiedLatest(entries, copy, served)) flag('unknown', 'latest_unclear', { at: served.at });
			continue;
		}
		const target = copy.find((entry) => entry.row.version_id === expected);
		if (target || partial) flag('wrong', 'latest_differs', { at: (target ?? served).at });
	}
}

function pairs(source, restored) {
	return Array.from(new Set([...source.rows.keys(), ...restored.rows.keys()]), (key) => [
		source.rows.get(key),
		restored.rows.get(key)
	]);
}

// The source list may be older than a genuine write after the cutoff, so it cannot rule one out.
const unaccounted = (source, entry) => (source.whole && !entry.after ? 'wrong' : 'unknown');

function compareVersions(source, restored, flag) {
	const summary = { expected: 0, matched: 0, after_cutoff: { source: 0, restored: 0 } };
	for (const [from, to] of pairs(source, restored)) {
		if (from?.after) summary.after_cutoff.source++;
		if (to?.after) summary.after_cutoff.restored++;
		const later = !from || from.after;
		if (!later) summary.expected++;
		if (from?.valid === false || to?.valid === false) continue;
		if (!to) {
			if (!later) flag(restored.whole ? 'wrong' : 'unknown', 'version_missing', { at: from.at });
		} else if (!from) {
			flag(unaccounted(source, to), 'version_unaccounted', { at: to.at });
		} else {
			const fields = sameVersion(from, to);
			if (from.created !== to.created) fields.push('created_at');
			if (fields.length) flag('wrong', 'version_differs', { at: to.at, fields });
			else if (!later) summary.matched++;
		}
	}
	compareLatest(source, restored, flag);
	return summary;
}

// Both rows give the same access at the cutoff. A restore can stop before the source's latest
// change, so a later change counts against the restored row only when the source does not list it.
function differentGrant(source, restored, cutoff) {
	const revoked = [source, restored].map(({ row }) => parseUtc(row.revoked_at));
	const fields = [];
	if (source.created !== restored.created) fields.push('created_at');
	if (restored.after && source.row.access !== restored.row.access) fields.push('access');
	if (revoked[0] !== revoked[1] && (restored.after || revoked[1] > cutoff))
		fields.push('revoked_at');
	return fields;
}

function compareGrants(source, restored, cutoff, flag) {
	const summary = { expected: 0, matched: 0, after_cutoff: { source: 0, restored: 0 } };
	for (const [from, to] of pairs(source, restored)) {
		if (from?.after) summary.after_cutoff.source++;
		if (to?.after) summary.after_cutoff.restored++;
		if (from?.valid === false || to?.valid === false) {
			if (from && !from.after) summary.expected++;
			continue;
		}
		const expected = accessAt(from, cutoff);
		const actual = accessAt(to, cutoff);
		if (expected !== 'none') summary.expected++;
		if (expected === null) flag('unknown', 'grant_changed_after_cutoff', { at: from.at });
		if (actual === null) flag('unknown', 'grant_changed_after_cutoff', { at: to.at });
		if (expected === null || actual === null) continue;
		if (!to) {
			if (expected !== 'none')
				flag(restored.whole ? 'wrong' : 'unknown', 'grant_missing', { at: from.at });
		} else if (!from) {
			flag(unaccounted(source, to), 'grant_unaccounted', { at: to.at });
		} else if (expected !== actual) {
			flag('wrong', 'grant_access_differs', { at: to.at, expected, actual });
		} else {
			const fields = differentGrant(from, to, cutoff);
			if (fields.length) flag('unknown', 'grant_differs', { at: to.at, fields });
			else if (expected !== 'none') summary.matched++;
		}
	}
	return summary;
}

/**
 * Compare what a workspace held at `cutoff` (milliseconds) with what a restore brought back.
 * Findings point at rows by position, so the result names no bucket, object or key.
 */
export function compareInventories(source, restored, cutoff) {
	const findings = [];
	const flag = (result, problem, detail) =>
		findings.push({ section: 'inventory', result, problem, ...detail });
	const listings = (kind) => [
		readListing('source', source, kind, cutoff, flag),
		readListing('restored', restored, kind, cutoff, flag)
	];
	const versions = listings('versions');
	const grants = listings('grants');
	const summary = {
		versions: compareVersions(...versions, flag),
		grants: compareGrants(...grants, cutoff, flag)
	};
	for (const kind of Object.keys(KINDS))
		if (summary[kind].expected === 0)
			flag('unknown', 'nothing_to_compare', { at: `source.${kind}` });
	// A workspace that exists only in later source rows is not part of the restore.
	const present = [versions, grants].flatMap(([from, to]) => [
		...[...from.rows.values()].filter((entry) => !entry.after),
		...to.rows.values()
	]);
	const contents = Array.from(versions[0].rows)
		.filter(([, entry]) => entry.valid && !entry.row.delete_marker)
		.map(([key, { row, after }]) => ({ row, after, restored: versions[1].rows.has(key) }));
	return {
		...summary,
		findings,
		workspaces: [...new Set(present.map((entry) => entry.row.workspace))],
		expectedContents: contents.filter(({ after }) => !after).map(({ row }) => row),
		laterContents: contents.filter(({ after, restored }) => after && restored).map(({ row }) => row)
	};
}
