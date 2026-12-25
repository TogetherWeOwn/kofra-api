---- MODULE E2eFixtureLifecycle ----
EXTENDS Naturals

CONSTANTS
    ENFORCE_LIFECYCLE,
    CLOSE_AFTER_STRIPE,
    SAFE_INTERRUPT

VARIABLES
    phase,
    tempDir,
    configFile,
    workerUp,
    workerReady,
    triggerActive,
    fixtureStage,
    workspaceState,
    billingRows,
    stripeState,
    leaseHeld,
    neighbourIntact,
    cleanupFailed,
    teardownFailed,
    cleanupCalledUnready,
    interrupted

vars == <<
    phase,
    tempDir,
    configFile,
    workerUp,
    workerReady,
    triggerActive,
    fixtureStage,
    workspaceState,
    billingRows,
    stripeState,
    leaseHeld,
    neighbourIntact,
    cleanupFailed,
    teardownFailed,
    cleanupCalledUnready,
    interrupted
>>

Init ==
    /\ phase = "idle"
    /\ tempDir = FALSE
    /\ configFile = FALSE
    /\ workerUp = FALSE
    /\ workerReady = FALSE
    /\ triggerActive = FALSE
    /\ fixtureStage = "none"
    /\ workspaceState = "none"
    /\ billingRows = "none"
    /\ stripeState = "none"
    /\ leaseHeld = FALSE
    /\ neighbourIntact = TRUE
    /\ cleanupFailed = FALSE
    /\ teardownFailed = FALSE
    /\ cleanupCalledUnready = FALSE
    /\ interrupted = FALSE

CreateTempDir ==
    /\ phase = "idle"
    /\ phase' = "setup_dir"
    /\ tempDir' = TRUE
    /\ UNCHANGED <<configFile, workerUp, workerReady, triggerActive, fixtureStage,
                   workspaceState, billingRows, stripeState, leaseHeld,
                   neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

WriteConfig ==
    /\ phase = "setup_dir"
    /\ phase' = "setup_config"
    /\ configFile' = TRUE
    /\ UNCHANGED <<tempDir, workerUp, workerReady, triggerActive, fixtureStage,
                   workspaceState, billingRows, stripeState, leaseHeld,
                   neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

StartWorker ==
    /\ phase = "setup_config"
    /\ phase' = "setup_worker"
    /\ workerUp' = TRUE
    /\ UNCHANGED <<tempDir, configFile, workerReady, triggerActive, fixtureStage,
                   workspaceState, billingRows, stripeState, leaseHeld,
                   neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

WorkerReady ==
    /\ phase = "setup_worker"
    /\ phase' = "ready"
    /\ workerReady' = TRUE
    /\ UNCHANGED <<tempDir, configFile, workerUp, triggerActive, fixtureStage,
                   workspaceState, billingRows, stripeState, leaseHeld,
                   neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

SetupFailBeforeReady ==
    /\ phase \in {"setup_dir", "setup_config", "setup_worker"}
    /\ phase' = "teardown_local"
    /\ cleanupCalledUnready' = IF ENFORCE_LIFECYCLE THEN FALSE ELSE TRUE
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, triggerActive, fixtureStage,
                   workspaceState, billingRows, stripeState, leaseHeld,
                   neighbourIntact, cleanupFailed, teardownFailed, interrupted>>

InterruptDuringMigration ==
    /\ phase = "setup_config"
    /\ interrupted' = TRUE
    /\ phase' = IF SAFE_INTERRUPT THEN "teardown_local" ELSE "done"
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, triggerActive, fixtureStage,
                   workspaceState, billingRows, stripeState, leaseHeld,
                   neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready>>

InterruptAfterReady ==
    /\ phase \in {"setup_worker", "ready"}
    /\ interrupted' = TRUE
    /\ phase' = IF SAFE_INTERRUPT THEN "teardown_local" ELSE "done"
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, triggerActive, fixtureStage,
                   workspaceState, billingRows, stripeState, leaseHeld,
                   neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready>>

InterruptDuringBilling ==
    /\ phase \in {"running", "teardown_journey"}
    /\ interrupted' = TRUE
    /\ phase' = IF SAFE_INTERRUPT THEN "teardown_local" ELSE "done"
    /\ leaseHeld' = IF SAFE_INTERRUPT THEN FALSE ELSE leaseHeld
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, triggerActive, fixtureStage,
                   workspaceState, billingRows, stripeState,
                   neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready>>

SeedUserOnly ==
    /\ phase = "ready"
    /\ phase' = "running"
    /\ fixtureStage' = "user_only"
    /\ workspaceState' = "none"
    /\ billingRows' = "none"
    /\ stripeState' = "none"
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, triggerActive,
                   leaseHeld, neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

SeedUnbilled ==
    /\ phase = "ready"
    /\ phase' = "running"
    /\ fixtureStage' = "unbilled"
    /\ workspaceState' = "active"
    /\ billingRows' = "none"
    /\ stripeState' = "none"
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, triggerActive,
                   leaseHeld, neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

SeedReservedNoCustomer ==
    /\ phase = "ready"
    /\ phase' = "running"
    /\ fixtureStage' = "reserved_no_customer"
    /\ workspaceState' = "active"
    /\ billingRows' = "present"
    /\ stripeState' = "none"
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, triggerActive,
                   leaseHeld, neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

SeedPartialCheckout ==
    /\ phase = "ready"
    /\ phase' = "running"
    /\ fixtureStage' = "checkout_only"
    /\ workspaceState' = "active"
    /\ billingRows' = "present"
    /\ stripeState' = "open"
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, triggerActive,
                   leaseHeld, neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

SeedFullBilled ==
    /\ phase = "ready"
    /\ phase' = "running"
    /\ fixtureStage' = "full_billed"
    /\ workspaceState' = "active"
    /\ billingRows' = "present"
    /\ stripeState' = "active"
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, triggerActive,
                   leaseHeld, neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

InstallTrigger ==
    /\ phase = "running"
    /\ triggerActive = FALSE
    /\ triggerActive' = TRUE
    /\ UNCHANGED <<phase, tempDir, configFile, workerUp, workerReady, fixtureStage,
                   workspaceState, billingRows, stripeState, leaseHeld,
                   neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

BeginJourneyTeardown ==
    /\ phase = "running"
    /\ phase' = "teardown_journey"
    /\ triggerActive' = IF ENFORCE_LIFECYCLE THEN FALSE ELSE triggerActive
    /\ leaseHeld' = IF billingRows = "present" THEN TRUE ELSE FALSE
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, fixtureStage,
                   workspaceState, billingRows, stripeState,
                   neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

BypassJourneyTeardown ==
    /\ ~ENFORCE_LIFECYCLE
    /\ phase = "running"
    /\ phase' = "teardown_local"
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, triggerActive, fixtureStage,
                   workspaceState, billingRows, stripeState, leaseHeld,
                   neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

JourneyTeardownStripeFail ==
    /\ phase = "teardown_journey"
    /\ stripeState \in {"open", "active"}
    /\ phase' = "teardown_retryable"
    /\ teardownFailed' = TRUE
    /\ leaseHeld' = FALSE
    /\ workspaceState' = IF CLOSE_AFTER_STRIPE THEN workspaceState ELSE "closed"
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, triggerActive, fixtureStage,
                   billingRows, stripeState, neighbourIntact, cleanupFailed, cleanupCalledUnready, interrupted>>

JourneyTeardownCommit ==
    /\ phase = "teardown_journey"
    /\ phase' = "teardown_local"
    /\ teardownFailed' = FALSE
    /\ leaseHeld' = FALSE
    /\ stripeState' = IF stripeState = "none" THEN "none" ELSE "ended"
    /\ billingRows' = "none"
    /\ workspaceState' = IF workspaceState = "none" THEN "none" ELSE "closed"
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, triggerActive, fixtureStage,
                   neighbourIntact, cleanupFailed, cleanupCalledUnready, interrupted>>

RetryJourneyTeardown ==
    /\ phase = "teardown_retryable"
    /\ workspaceState # "closed"
    /\ phase' = "teardown_journey"
    /\ leaseHeld' = IF billingRows = "present" THEN TRUE ELSE FALSE
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, triggerActive, fixtureStage,
                   workspaceState, billingRows, stripeState,
                   neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

AbortAfterTeardownFailure ==
    /\ phase = "teardown_retryable"
    /\ phase' = "teardown_local"
    /\ UNCHANGED <<tempDir, configFile, workerUp, workerReady, triggerActive, fixtureStage,
                   workspaceState, billingRows, stripeState, leaseHeld,
                   neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

TeardownLocalClean ==
    /\ phase = "teardown_local"
    /\ phase' = "done"
    /\ workerUp' = FALSE
    /\ workerReady' = FALSE
    /\ tempDir' = FALSE
    /\ configFile' = FALSE
    /\ triggerActive' = IF ENFORCE_LIFECYCLE THEN FALSE ELSE triggerActive
    /\ UNCHANGED <<fixtureStage, workspaceState, billingRows, stripeState, leaseHeld,
                   neighbourIntact, cleanupFailed, teardownFailed, cleanupCalledUnready, interrupted>>

TeardownLocalStepError ==
    /\ phase = "teardown_local"
    /\ tempDir = TRUE
    /\ phase' = "done"
    /\ cleanupFailed' = TRUE
    /\ workerUp' = FALSE
    /\ workerReady' = FALSE
    /\ tempDir' = FALSE
    /\ configFile' = IF ENFORCE_LIFECYCLE THEN FALSE ELSE configFile
    /\ triggerActive' = IF ENFORCE_LIFECYCLE THEN FALSE ELSE triggerActive
    /\ UNCHANGED <<fixtureStage, workspaceState, billingRows, stripeState, leaseHeld,
                   neighbourIntact, teardownFailed, cleanupCalledUnready, interrupted>>

Done ==
    /\ phase = "done"
    /\ UNCHANGED vars

Next ==
    \/ CreateTempDir
    \/ WriteConfig
    \/ StartWorker
    \/ WorkerReady
    \/ SetupFailBeforeReady
    \/ InterruptDuringMigration
    \/ InterruptAfterReady
    \/ InterruptDuringBilling
    \/ SeedUserOnly
    \/ SeedUnbilled
    \/ SeedReservedNoCustomer
    \/ SeedPartialCheckout
    \/ SeedFullBilled
    \/ InstallTrigger
    \/ BeginJourneyTeardown
    \/ BypassJourneyTeardown
    \/ JourneyTeardownStripeFail
    \/ JourneyTeardownCommit
    \/ RetryJourneyTeardown
    \/ AbortAfterTeardownFailure
    \/ TeardownLocalClean
    \/ TeardownLocalStepError
    \/ Done

Spec == Init /\ [][Next]_vars

NoLeakedLocalResources ==
    phase = "done" => (~tempDir /\ ~configFile /\ ~workerUp /\ ~triggerActive)

NoMaskedSetupError ==
    ~cleanupCalledUnready

NoClosedWorkspaceWithBillingLeft ==
    workspaceState = "closed" => (billingRows = "none" /\ stripeState \in {"none", "ended"})

NeighboursUntouched ==
    neighbourIntact

RestoredOnCleanFinish ==
    (phase = "done" /\ ~teardownFailed /\ ~interrupted /\ fixtureStage # "none") =>
        ((workspaceState = "none" \/ workspaceState = "closed")
            /\ (fixtureStage = "user_only" \/ workspaceState = "closed")
            /\ billingRows = "none"
            /\ stripeState \in {"none", "ended"}
            /\ ~leaseHeld)
====
