export const title = 'Scheduled cost analytics bridge and zero-vs-failure model';

export const colors = {
	Start: 'blue',
	Bridge: 'teal',
	Fetch: 'purple',
	Recorded: 'orange',
	Failed: 'pink'
};

const stageLabel = {
	request: 'request stage',
	http_status: 'HTTP status stage',
	rejected: 'body validation stage',
	write: 'D1 write stage'
};

export function state(v) {
	if (v.phase === 'idle') return 'Waiting for cron tick';
	if (v.phase === 'built') {
		return v.callerSignal ? 'Request built with caller AbortSignal' : 'Bridge-safe request built';
	}
	if (v.phase === 'bridged') {
		return v.bridgeTimeout
			? 'Private bridge running with 15s timeout'
			: 'Private bridge running without timeout';
	}
	if (v.phase === 'fetched') {
		if (v.outcome === 'zero_points') return 'Empty streamed day parsed';
		if (v.outcome === 'measured_zero') return 'Measured zero parsed';
		return 'Positive usage parsed';
	}
	if (v.outcome === 'clone_error') return 'Bridge rejected AbortSignal';
	if (v.loggedError) {
		const rowNote = v.d1Row === 'row_positive' ? 'prior snapshot kept' : 'day stays missing';
		return `Failed at ${stageLabel[v.stage]}, ${rowNote}`;
	}
	if (v.outcome === 'zero_points') return 'Retried without error';
	if (v.d1Row === 'row_zero') return 'Measured zero stored';
	if (v.d1Row === 'row_positive') return 'Positive snapshot stored';
	return 'Measured zero dropped';
}

export function group(v) {
	if (v.phase === 'idle') return 'Start';
	if (v.phase === 'built' || v.phase === 'bridged') return 'Bridge';
	if (v.phase === 'fetched') return 'Fetch';
	return v.loggedError || v.outcome === 'clone_error' || v.d1Row === 'absent'
		? 'Failed'
		: 'Recorded';
}

export function step(action, from, to) {
	if (action === 'Done') return null;
	if (action === 'BuildRequest') {
		return to.callerSignal ? 'build request with caller AbortSignal' : 'build bridge-safe request';
	}
	if (action === 'BridgeRejectsSignal') return 'Worker Loader rejects AbortSignal';
	if (action === 'BridgeForwards') {
		return to.bridgeTimeout
			? 'forward across private bridge with 15s timeout'
			: 'forward across private bridge without timeout';
	}
	if (action === 'TimeoutBeforeHeaders') return '15s bridge timeout fires';
	if (action === 'HttpRefused') return 'Cloudflare refuses HTTP status';
	if (action === 'BodyFailed') return 'response body aborts or fails validation';
	if (action === 'ProviderMeasuredZero') return 'provider returns measured zero';
	if (action === 'ProviderZeroStreamedPoints') return 'provider returns zero streamed points';
	if (action === 'ProviderPositive') return 'provider returns positive usage';
	if (action === 'SkipZeroStreamed') return 'skip row and retry next hour';
	if (action === 'DropMeasuredZeroBug') return 'drop measured zero row';
	if (action === 'WriteFailed') return 'D1 upsert fails';
	if (action === 'WriteRow') {
		return to.d1Row === 'row_positive' && from.outcome === 'measured_zero'
			? 'keep prior positive snapshot'
			: 'upsert D1 row';
	}
	return action;
}
