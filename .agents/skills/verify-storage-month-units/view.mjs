export const title = 'Cost telemetry storage unit basis across calendar months';

export const state = (v) => {
	if (v.phase === 'idle') return 'Ready for report request';
	if (v.phase === 'period_selected') return `${v.month} selected (${v.calDays}d calendar)`;
	if (v.phase === 'fixed_prorated') return `Fixed plans prorated (${v.month})`;
	return `Report built (${v.month}, ${v.source})`;
};

export const group = (v) => {
	if (v.phase === 'idle') return 'Start';
	if (v.phase === 'reported') return 'Reported';
	return 'Compute';
};

export const colors = {
	Start: 'blue',
	Compute: 'teal',
	Reported: 'purple'
};

export const step = (action, _from, to) => {
	if (action === 'SelectPeriod') return `select ${to.month} window`;
	if (action === 'ProrateFixedPlans') return 'prorate fixed plans by calendar days';
	if (action === 'ComputeStorageRates') return `compute R2 rate from ${to.source}`;
	return 'done';
};
