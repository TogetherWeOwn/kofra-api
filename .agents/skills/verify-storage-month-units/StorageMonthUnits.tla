---- MODULE StorageMonthUnits ----
EXTENDS Integers

CONSTANTS LogicalBasis

Months == {"Feb28", "LeapFeb29", "Nov30", "Dec31"}
Sources == {"WorkspaceSamples", "PortfolioSnapshot"}
Windows == {"OneDay", "TwoDays", "FullMonth"}

MonthDays(m) ==
    CASE m = "Feb28"     -> 28
      [] m = "LeapFeb29" -> 29
      [] m = "Nov30"     -> 30
      [] m = "Dec31"     -> 31

WindowDays(m, w) ==
    CASE w = "OneDay"    -> 1
      [] w = "TwoDays"   -> 2
      [] w = "FullMonth" -> MonthDays(m)

DailyLogicalGb(s) ==
    CASE s = "WorkspaceSamples"  -> 300
      [] s = "PortfolioSnapshot" -> 2000

DailyR2Gb == 630

VARIABLES phase, month, window, source, observedDays, calDays,
          physicalNum, logicalNum, logicalDenom, fixedNum, fixedDenom

vars == <<phase, month, window, source, observedDays, calDays,
          physicalNum, logicalNum, logicalDenom, fixedNum, fixedDenom>>

Init ==
    /\ phase = "idle"
    /\ month = "None"
    /\ window = "None"
    /\ source = "None"
    /\ observedDays = 0
    /\ calDays = 0
    /\ physicalNum = 0
    /\ logicalNum = 0
    /\ logicalDenom = 0
    /\ fixedNum = 0
    /\ fixedDenom = 0

SelectPeriod ==
    /\ phase = "idle"
    /\ \E m \in Months, w \in Windows :
        /\ phase' = "period_selected"
        /\ month' = m
        /\ window' = w
        /\ observedDays' = WindowDays(m, w)
        /\ calDays' = MonthDays(m)
        /\ UNCHANGED <<source, physicalNum, logicalNum, logicalDenom, fixedNum, fixedDenom>>

ProrateFixedPlans ==
    /\ phase = "period_selected"
    /\ phase' = "fixed_prorated"
    /\ fixedNum' = 24 * observedDays
    /\ fixedDenom' = calDays
    /\ UNCHANGED <<month, window, source, observedDays, calDays, physicalNum, logicalNum, logicalDenom>>

ComputeStorageRates ==
    /\ phase = "fixed_prorated"
    /\ \E s \in Sources :
        /\ phase' = "reported"
        /\ source' = s
        /\ physicalNum' = DailyR2Gb * observedDays
        /\ logicalNum' = DailyLogicalGb(s) * observedDays
        /\ logicalDenom' = IF LogicalBasis = "contracted30" THEN 30 ELSE calDays
        /\ UNCHANGED <<month, window, observedDays, calDays, fixedNum, fixedDenom>>

Done ==
    /\ phase = "reported"
    /\ UNCHANGED vars

Next ==
    \/ SelectPeriod
    \/ ProrateFixedPlans
    \/ ComputeStorageRates
    \/ Done

UnitRateMatchesContract ==
    phase = "reported" =>
        physicalNum * logicalDenom * DailyLogicalGb(source) = 30 * logicalNum * DailyR2Gb

FixedPlanCalendarProration ==
    phase \in {"fixed_prorated", "reported"} =>
        /\ fixedDenom = calDays
        /\ (window = "FullMonth" => fixedNum = 24 * fixedDenom)

====
