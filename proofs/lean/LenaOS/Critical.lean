/-
  LenaOS bundle 2: small critical-property proofs.

  These are deliberately small models of decision cores, not a
  proof of the whole kernel.  Each model mirrors the corresponding
  Rust guard:

  * face+PIN unlock requires PIN, face match and liveness;
  * Drive sync requires the off-by-default mirror to be enabled;
  * notification/WireGuard counters must strictly increase;
  * bounded queues stay bounded;
  * SMB path filtering removes traversal components;
  * installer writes require a verified backup;
  * OSK hit-testing stays inside the panel.

  No Mathlib and no `sorry`.
-/

namespace LenaOS.Critical

/-- Face+PIN decision model (`bundle2::facepin::decide`). -/
def facePinUnlock (pinOk faceOk liveOk : Bool) : Bool :=
  pinOk && faceOk && liveOk

theorem facePinUnlock_requires_pin {pinOk faceOk liveOk : Bool}
    (h : facePinUnlock pinOk faceOk liveOk = true) : pinOk = true := by
  simp [facePinUnlock] at h
  exact h.1.1

theorem facePinUnlock_requires_face {pinOk faceOk liveOk : Bool}
    (h : facePinUnlock pinOk faceOk liveOk = true) : faceOk = true := by
  simp [facePinUnlock] at h
  exact h.1.2

theorem facePinUnlock_requires_liveness {pinOk faceOk liveOk : Bool}
    (h : facePinUnlock pinOk faceOk liveOk = true) : liveOk = true := by
  simp [facePinUnlock] at h
  exact h.2

theorem no_face_only_unlock {faceOk liveOk : Bool} :
    facePinUnlock false faceOk liveOk = false := by
  simp [facePinUnlock]

theorem no_pin_only_unlock {pinOk : Bool} :
    facePinUnlock pinOk false true = false := by
  simp [facePinUnlock]

theorem no_static_photo_unlock {pinOk faceOk : Bool} :
    facePinUnlock pinOk faceOk false = false := by
  simp [facePinUnlock]

/-- Drive mirror configuration model.  The default is disabled. -/
structure DriveConfig where
  enabled : Bool
  configured : Bool
  unlocked : Bool
deriving DecidableEq, Repr

def driveDefault : DriveConfig :=
  { enabled := false, configured := false, unlocked := false }

def driveSyncAllowed (cfg : DriveConfig) : Bool :=
  cfg.enabled && cfg.configured && cfg.unlocked

theorem drive_default_off : driveDefault.enabled = false := rfl

theorem drive_default_cannot_sync :
    driveSyncAllowed driveDefault = false := rfl

theorem drive_sync_requires_enabled {cfg : DriveConfig}
    (h : driveSyncAllowed cfg = true) : cfg.enabled = true := by
  simp [driveSyncAllowed] at h
  exact h.1.1

theorem drive_sync_requires_configured {cfg : DriveConfig}
    (h : driveSyncAllowed cfg = true) : cfg.configured = true := by
  simp [driveSyncAllowed] at h
  exact h.1.2

theorem drive_sync_requires_unlocked {cfg : DriveConfig}
    (h : driveSyncAllowed cfg = true) : cfg.unlocked = true := by
  simp [driveSyncAllowed] at h
  exact h.2

/-- Replay-counter model shared by notifications and WireGuard. -/
def counterAccepted (last next : Nat) : Bool :=
  decide (last < next)

theorem accepted_counter_increases {last next : Nat}
    (h : counterAccepted last next = true) : last < next := by
  simpa [counterAccepted] using h

theorem replayed_counter_rejected (n : Nat) :
    counterAccepted n n = false := by
  simp [counterAccepted]

theorem stale_counter_rejected {last next : Nat} (h : next ≤ last) :
    counterAccepted last next = false := by
  simp [counterAccepted, Nat.not_lt.mpr h]

/-- Bounded notification/history queue model: pushing into a full
    queue drops the oldest item, so length never exceeds the cap. -/
def pushBounded {α : Type} (cap : Nat) (queue : List α) (item : α) : List α :=
  if queue.length < cap then
    queue ++ [item]
  else
    match queue with
    | [] => []
    | _ :: rest => rest ++ [item]

theorem pushBounded_length_le {α : Type} {cap : Nat}
    {queue : List α} {item : α}
    (hcap : 0 < cap) (hqueue : queue.length ≤ cap) :
    (pushBounded cap queue item).length ≤ cap := by
  unfold pushBounded
  by_cases hlt : queue.length < cap
  · simp [hlt, List.length_append]
    omega
  · simp [hlt]
    cases queue with
    | nil => simp
    | cons _ rest =>
        simp [List.length_append]
        omega

/-- SMB path-component filter model.  The Rust resolver rejects a
    path containing `..`; this filter is the equivalent normalising
    view used to state the confinement invariant. -/
def safeComponent (component : String) : Bool :=
  component != ".." && component != "." && !(component.contains ':')

def filterPath (components : List String) : List String :=
  components.filter safeComponent

theorem filtered_path_has_no_traversal {components : List String}
    {component : String} (h : component ∈ filterPath components) :
    component ≠ ".." := by
  unfold filterPath at h
  rw [List.mem_filter] at h
  have hs := h.2
  simp [safeComponent] at hs
  exact hs.1.1

theorem filtered_path_has_no_drive_component {components : List String}
    {component : String} (h : component ∈ filterPath components) :
    ¬ ':' ∈ component.toList := by
  unfold filterPath at h
  rw [List.mem_filter] at h
  have hs := h.2
  simp [safeComponent] at hs
  exact hs.2

/-- Installer state model: writing is allowed only in the
    backup-verified state. -/
inductive InstallerState where
  | idle
  | backingUp
  | backupVerified
  | writing
  | verifying
  | done
  | failed
deriving DecidableEq, Repr

def installerCanWrite : InstallerState → Bool
  | .backupVerified => true
  | _ => false

theorem installer_write_requires_verified_backup
    {state : InstallerState} (h : installerCanWrite state = true) :
    state = .backupVerified := by
  cases state <;> simp [installerCanWrite] at h ⊢

theorem installer_idle_cannot_write :
    installerCanWrite .idle = false := rfl

theorem installer_backing_up_cannot_write :
    installerCanWrite .backingUp = false := rfl

/-- OSK geometry model: a hit is only produced for points inside
    the panel rectangle. -/
def oskHit (panelX panelY panelW panelH x y : Int) : Bool :=
  decide (panelX ≤ x ∧ x < panelX + panelW ∧
          panelY ≤ y ∧ y < panelY + panelH)

theorem osk_hit_inside_panel {panelX panelY panelW panelH x y : Int}
    (h : oskHit panelX panelY panelW panelH x y = true) :
    panelX ≤ x ∧ x < panelX + panelW ∧
    panelY ≤ y ∧ y < panelY + panelH := by
  simpa [oskHit] using h

theorem osk_outside_left_misses {panelX panelY panelW panelH x y : Int}
    (h : x < panelX) :
    oskHit panelX panelY panelW panelH x y = false := by
  simp [oskHit, Int.not_le.mpr h]

end LenaOS.Critical
