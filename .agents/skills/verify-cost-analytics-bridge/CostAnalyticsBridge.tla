---- MODULE CostAnalyticsBridge ----
CONSTANTS
	AllowCallerSignal,
	DropMeasuredZero,
	EnforceBridgeTimeout

VARIABLES
	source,
	prior,
	phase,
	callerSignal,
	bridgeTimeout,
	outcome,
	stage,
	d1Row,
	loggedError

vars == <<source, prior, phase, callerSignal, bridgeTimeout, outcome, stage, d1Row, loggedError>>

Sources == {"graphql", "downloads", "streamedDownloads"}
Priors == {"absent", "positive"}
Phases == {"idle", "built", "bridged", "fetched", "done"}
Outcomes == {
	"none",
	"clone_error",
	"timeout_pre",
	"http_error",
	"body_abort",
	"invalid_body",
	"write_error",
	"measured_zero",
	"zero_points",
	"positive"
}
Stages == {"none", "request", "http_status", "rejected", "write", "ok"}
Rows == {"absent", "row_zero", "row_positive"}

TypeOK ==
	/\ source \in ({"none"} \cup Sources)
	/\ prior \in Priors
	/\ phase \in Phases
	/\ callerSignal \in BOOLEAN
	/\ bridgeTimeout \in BOOLEAN
	/\ outcome \in Outcomes
	/\ stage \in Stages
	/\ d1Row \in Rows
	/\ loggedError \in BOOLEAN

Init ==
	/\ source = "none"
	/\ prior = "absent"
	/\ phase = "idle"
	/\ callerSignal = FALSE
	/\ bridgeTimeout = FALSE
	/\ outcome = "none"
	/\ stage = "none"
	/\ d1Row = "absent"
	/\ loggedError = FALSE

BuildRequest ==
	/\ phase = "idle"
	/\ \E s \in Sources, p \in Priors, sig \in (IF AllowCallerSignal THEN {FALSE, TRUE} ELSE {FALSE}):
		/\ source' = s
		/\ prior' = p
		/\ d1Row' = IF p = "positive" THEN "row_positive" ELSE "absent"
		/\ callerSignal' = sig
		/\ bridgeTimeout' = FALSE
		/\ outcome' = "none"
		/\ stage' = "request"
		/\ loggedError' = FALSE
		/\ phase' = "built"

BridgeRejectsSignal ==
	/\ phase = "built"
	/\ callerSignal = TRUE
	/\ outcome' = "clone_error"
	/\ loggedError' = TRUE
	/\ phase' = "done"
	/\ UNCHANGED <<source, prior, callerSignal, bridgeTimeout, stage, d1Row>>

BridgeForwards ==
	/\ phase = "built"
	/\ callerSignal = FALSE
	/\ bridgeTimeout' = EnforceBridgeTimeout
	/\ phase' = "bridged"
	/\ UNCHANGED <<source, prior, callerSignal, outcome, stage, d1Row, loggedError>>

TimeoutBeforeHeaders ==
	/\ phase = "bridged"
	/\ bridgeTimeout = TRUE
	/\ outcome' = "timeout_pre"
	/\ stage' = "request"
	/\ loggedError' = TRUE
	/\ phase' = "done"
	/\ UNCHANGED <<source, prior, callerSignal, bridgeTimeout, d1Row>>

HttpRefused ==
	/\ phase = "bridged"
	/\ outcome' = "http_error"
	/\ stage' = "http_status"
	/\ loggedError' = TRUE
	/\ phase' = "done"
	/\ UNCHANGED <<source, prior, callerSignal, bridgeTimeout, d1Row>>

BodyFailed ==
	/\ phase = "bridged"
	/\ \E kind \in {"body_abort", "invalid_body"}:
		/\ outcome' = kind
		/\ stage' = "rejected"
		/\ loggedError' = TRUE
		/\ phase' = "done"
	/\ UNCHANGED <<source, prior, callerSignal, bridgeTimeout, d1Row>>

ProviderMeasuredZero ==
	/\ phase = "bridged"
	/\ outcome' = "measured_zero"
	/\ phase' = "fetched"
	/\ UNCHANGED <<source, prior, callerSignal, bridgeTimeout, stage, d1Row, loggedError>>

ProviderZeroStreamedPoints ==
	/\ phase = "bridged"
	/\ source = "streamedDownloads"
	/\ outcome' = "zero_points"
	/\ phase' = "fetched"
	/\ UNCHANGED <<source, prior, callerSignal, bridgeTimeout, stage, d1Row, loggedError>>

ProviderPositive ==
	/\ phase = "bridged"
	/\ outcome' = "positive"
	/\ phase' = "fetched"
	/\ UNCHANGED <<source, prior, callerSignal, bridgeTimeout, stage, d1Row, loggedError>>

SkipZeroStreamed ==
	/\ phase = "fetched"
	/\ source = "streamedDownloads"
	/\ outcome = "zero_points"
	/\ stage' = "ok"
	/\ loggedError' = FALSE
	/\ phase' = "done"
	/\ UNCHANGED <<source, prior, callerSignal, bridgeTimeout, outcome, d1Row>>

DropMeasuredZeroBug ==
	/\ phase = "fetched"
	/\ DropMeasuredZero = TRUE
	/\ source \in {"graphql", "downloads"}
	/\ outcome = "measured_zero"
	/\ stage' = "ok"
	/\ loggedError' = FALSE
	/\ phase' = "done"
	/\ UNCHANGED <<source, prior, callerSignal, bridgeTimeout, outcome, d1Row>>

WriteFailed ==
	/\ phase = "fetched"
	/\ ~(source = "streamedDownloads" /\ outcome = "zero_points")
	/\ ~(DropMeasuredZero = TRUE /\ source \in {"graphql", "downloads"} /\ outcome = "measured_zero")
	/\ outcome' = "write_error"
	/\ stage' = "write"
	/\ loggedError' = TRUE
	/\ phase' = "done"
	/\ UNCHANGED <<source, prior, callerSignal, bridgeTimeout, d1Row>>

WriteRow ==
	/\ phase = "fetched"
	/\ ~(source = "streamedDownloads" /\ outcome = "zero_points")
	/\ ~(DropMeasuredZero = TRUE /\ source \in {"graphql", "downloads"} /\ outcome = "measured_zero")
	/\ d1Row' =
		IF outcome = "positive" THEN "row_positive"
		ELSE IF source = "streamedDownloads" THEN "row_zero"
		ELSE IF prior = "positive" THEN "row_positive"
		ELSE "row_zero"
	/\ stage' = "ok"
	/\ loggedError' = FALSE
	/\ phase' = "done"
	/\ UNCHANGED <<source, prior, callerSignal, bridgeTimeout, outcome>>

Done ==
	/\ phase = "done"
	/\ UNCHANGED vars

Next ==
	\/ BuildRequest
	\/ BridgeRejectsSignal
	\/ BridgeForwards
	\/ TimeoutBeforeHeaders
	\/ HttpRefused
	\/ BodyFailed
	\/ ProviderMeasuredZero
	\/ ProviderZeroStreamedPoints
	\/ ProviderPositive
	\/ SkipZeroStreamed
	\/ DropMeasuredZeroBug
	\/ WriteFailed
	\/ WriteRow
	\/ Done

Spec == Init /\ [][Next]_vars

NoBridgeSignal ==
	phase /= "idle" => (callerSignal = FALSE /\ outcome /= "clone_error")

BridgeTimeoutEnforced ==
	(phase \in {"bridged", "fetched"} \/ (phase = "done" /\ outcome /= "clone_error"))
		=> bridgeTimeout = TRUE

FailedReadNeverZero ==
	(phase = "done" /\ loggedError /\ prior = "absent") => d1Row = "absent"

FailedReadMatchesStage ==
	/\ (outcome = "timeout_pre" => stage = "request")
	/\ (outcome = "http_error" => stage = "http_status")
	/\ (outcome \in {"body_abort", "invalid_body"} => stage = "rejected")
	/\ (outcome = "write_error" => stage = "write")

MeasuredZeroRecorded ==
	(phase = "done" /\ outcome = "measured_zero" /\ prior = "absent")
		=> (d1Row = "row_zero" /\ ~loggedError)

ZeroPointsStreamedRetriedCleanly ==
	(phase = "done" /\ outcome = "zero_points" /\ prior = "absent")
		=> (d1Row = "absent" /\ ~loggedError)

RefreshPreservesPositive ==
	(phase = "done" /\ prior = "positive" /\ (loggedError \/ (source /= "streamedDownloads" /\ outcome = "measured_zero") \/ outcome = "zero_points"))
		=> d1Row = "row_positive"

====
