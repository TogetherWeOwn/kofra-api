export const title = 'Local e2e fixture and billing journey lifecycle';

export const colors = {
	setup: 'blue',
	active: 'teal',
	teardown: 'orange',
	done: 'purple'
};

export const group = (v) => {
	if (v.phase === 'idle' || v.phase.startsWith('setup_') || v.phase === 'ready') return 'setup';
	if (v.phase === 'running') return 'active';
	if (v.phase.startsWith('teardown_')) return 'teardown';
	return 'done';
};

export const state = (v) => {
	if (v.phase === 'done') {
		if (v.tempDir || v.configFile || v.workerUp || v.triggerActive) {
			if (v.interrupted) return 'Done: Ctrl-C leaked local worker or temp files';
			return v.cleanupCalledUnready
				? 'Done: masked setup error and leaked resources'
				: 'Done: leaked local resources';
		}
		if (v.cleanupCalledUnready) return 'Done: setup error masked by cleanup';
		if (v.workspaceState === 'closed' && v.billingRows === 'present') {
			return 'Done: workspace closed with billing rows left';
		}
		if (
			!v.teardownFailed &&
			!v.interrupted &&
			v.fixtureStage !== 'none' &&
			(v.workspaceState === 'active' || v.billingRows === 'present')
		) {
			return 'Done: fixture abandoned without teardown';
		}
		if (v.interrupted) return 'Done (interrupted, local cleaned)';
		return v.teardownFailed ? 'Done (local cleaned, fixture retryable)' : 'Done (restored)';
	}
	if (v.cleanupCalledUnready) return 'Setup failed, cleanup masked error';
	if (v.phase === 'teardown_retryable') {
		return v.workspaceState === 'closed'
			? 'Teardown failed with workspace closed'
			: 'Teardown failed, fixture intact for retry';
	}
	if (v.phase === 'teardown_journey') return 'Running journey teardown';
	if (v.phase === 'teardown_local') return 'Cleaning local worker and temp files';
	if (v.phase === 'running') {
		return v.triggerActive ? 'Journey active with injected trigger' : 'Journey active';
	}
	if (v.phase === 'ready') return 'Local worker ready';
	if (v.phase === 'setup_worker') return 'Starting local worker';
	if (v.phase === 'setup_config') return 'Config and vars written';
	if (v.phase === 'setup_dir') return 'Temp directory created';
	return 'Idle';
};

export const step = (action) => {
	switch (action) {
		case 'CreateTempDir':
			return 'create temp directory';
		case 'WriteConfig':
			return 'write config and vars';
		case 'StartWorker':
			return 'spawn local worker';
		case 'WorkerReady':
			return 'worker responds ready';
		case 'SetupFailBeforeReady':
			return 'partial setup fails';
		case 'InterruptDuringMigration':
			return 'Ctrl-C during migration';
		case 'InterruptAfterReady':
			return 'Ctrl-C after worker start or ready';
		case 'InterruptDuringBilling':
			return 'Ctrl-C during billing tests';
		case 'SeedUserOnly':
		case 'SeedUnbilled':
		case 'SeedReservedNoCustomer':
		case 'SeedPartialCheckout':
		case 'SeedFullBilled':
			return 'seed synthetic journey fixture';
		case 'InstallTrigger':
			return 'inject database fault trigger';
		case 'BeginJourneyTeardown':
			return 'enter journey teardown boundary';
		case 'BypassJourneyTeardown':
			return 'skip journey teardown on failure';
		case 'JourneyTeardownStripeFail':
			return 'Stripe cleanup fails';
		case 'JourneyTeardownCommit':
			return 'commit final teardown batch';
		case 'RetryJourneyTeardown':
			return 'retry journey teardown';
		case 'AbortAfterTeardownFailure':
			return 'exit after teardown failure';
		case 'TeardownLocalClean':
			return 'clean local worker and files';
		case 'TeardownLocalStepError':
			return 'one local cleanup step errors';
		case 'Done':
			return null;
		default:
			return action;
	}
};
