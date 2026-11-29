// Distinct non-secret service-token sentinels for the local-only fake.
export const fixtureTokens = {
	standard: 'fixture-standard-token',
	confirmed: 'fixture-confirmed-token'
};

export const storageBindingVariables = {
	STORAGE_PLANE: 'mgmt',
	STORAGE_MGMT_TOKEN: fixtureTokens.standard,
	STORAGE_MGMT_TOKEN_CONFIRMED: fixtureTokens.confirmed
};
