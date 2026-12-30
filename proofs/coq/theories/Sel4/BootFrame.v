(* SPDX-License-Identifier: Apache-2.0 *)
(* SPDX-FileCopyrightText: 2026 Y4 contributors *)

(** Use Rocq's inductive [runs] relation to compose seL4 call traces
    beyond the single-step contracts in Verus. Each boot-time frame
    has one capability and no aliases outside the bootstrap path.
    Model the seL4 wrapper calls in kernel/src/frames.rs after Retype succeeds.
    The syscall results are inputs. This does not verify the FFI or the MMU. *)
From Ltac2 Require Import Ltac2.
From Coq Require Import Arith.PeanoNat.
Set Default Proof Mode "Ltac2".

(** Linearize entry attempts at the locked bit-test-and-set before the
    first stack access. Count admissions, including after an earlier
    caller failed. BootInfo is a snapshot, so there is no reset step. *)
Inductive admissions : bool -> nat -> Prop :=
| initial : admissions false 0
| claim : forall n, admissions false n -> admissions true (S n)
| reject : forall n, admissions true n -> admissions true n.

Theorem exclusive_boot (claimed : bool) (n : nat) :
  admissions claimed n -> n = (if claimed then 1 else 0).
Proof.
  intro h. induction h; simpl in *.
  - reflexivity.
  - now f_equal.
  - assumption.
Qed.

Inductive slot := Empty | Frame | Mapped.
Inductive action := Map (ok : bool) | CheckWord | Unmap (ok : bool) | Delete (ok : bool).

(** A missing transition means the caller violated the protocol.
    Deleting the sole frame cap also finalises a remaining mapping. *)
Inductive step : slot -> action -> slot -> Prop :=
| map_frame : forall ok : bool, step Frame (Map ok) (if ok then Mapped else Frame)
| check_word : step Mapped CheckWord Mapped
| unmap_frame : forall ok : bool, step Mapped (Unmap ok) (if ok then Frame else Mapped)
| delete_frame : forall s (ok : bool), s <> Empty ->
    step s (Delete ok) (if ok then Empty else s).

Inductive runs : slot -> list action -> slot -> Prop :=
| done : forall s, runs s nil s
| next : forall s a t rest u, step s a t -> runs t rest u -> runs s (a :: rest) u.

Definition probe (mapped unmapped deleted : bool) : list action :=
  if mapped then Map true :: CheckWord :: Unmap unmapped :: Delete deleted :: nil
  else Map false :: Delete deleted :: nil.

(** A failed readback follows the same cleanup path as a matching one.
    The probe only touches mapped memory and frees its slot iff Delete succeeds. *)
Theorem probe_cleanup (mapped unmapped deleted : bool) :
  exists final, runs Frame (probe mapped unmapped deleted) final /\
                (final = Empty <-> deleted = true).
Proof.
  destruct mapped; destruct unmapped; destruct deleted; simpl; eexists; split.
  all: try (repeat (eapply next > [ constructor; try discriminate | simpl ]); apply done).
  all: simpl; split; intros; first [ reflexivity | discriminate ].
Qed.

(** Model one bitmap position and its exclusive virtual page. Issuing
    the unique reservation sets its bit. A failed Retype or Delete
    leaves the position quarantined. *)
Inductive state := Available | Reserved | Quarantined.
Inductive event := Reserve | Finish (retyped deleted : bool).

Inductive transition : state -> event -> state -> Prop :=
| acquire : transition Available Reserve Reserved
| finish : forall r d, transition Reserved (Finish r d)
    (if andb r d then Available else Quarantined).

Theorem reserve_only_once (s t : state) :
  transition s Reserve t -> forall u, ~ transition t Reserve u.
Proof. intros h u k. inversion h; subst; inversion k. Qed.

Theorem reuse_requires_delete (s t : state) (r d : bool) :
  transition s (Finish r d) t ->
  ((exists u, transition t Reserve u) <-> r = true /\ d = true).
Proof.
  intro h. inversion h; subst. destruct r; destruct d; simpl; split.
  - intro h1. split; reflexivity.
  - intro h1. exists Reserved. constructor.
  - intros [u k]. inversion k.
  - intros [a b]. discriminate.
  - intros [u k]. inversion k.
  - intros [a b]. discriminate.
  - intros [u k]. inversion k.
  - intros [a b]. discriminate.
Qed.

(** A RAM untyped supplies only equal-sized 4 KiB children. The cursor
    counts pages issued since the last reset, including deleted siblings.
    After the last child disappears seL4 can reset on the next Retype.
    Uncertain outcomes permanently disable this source for this boot. *)
Inductive source := Ready (issued live : nat) | Disabled.

Definition allocate (capacity : nat) (s : source) : option source :=
  match s with
  | Ready issued live =>
      if Nat.ltb issued capacity then Some (Ready (S issued) (S live)) else None
  | Disabled => None
  end.

Definition retire (issued remaining : nat) (deleted : bool) : source :=
  if deleted then
    match remaining with
    | 0 => Ready 0 0
    | S n => Ready issued (S n)
    end
  else Disabled.

Theorem full_with_siblings (capacity n : nat) :
  allocate capacity (retire capacity (S n) true) = None.
Proof.
  unfold allocate, retire. rewrite Nat.ltb_irrefl. reflexivity.
Qed.

Theorem last_child_resets (issued capacity : nat) :
  allocate (S capacity) (retire issued 0 true) = Some (Ready 1 1).
Proof. reflexivity. Qed.

Theorem failed_cleanup_disables (issued remaining capacity : nat) :
  allocate capacity (retire issued remaining false) = None.
Proof. reflexivity. Qed.

(** The C boundary checks that the complete page fits before converting
    page indices to byte addresses. Work in page units here. *)
Definition virtual_page (base offset : nat) := base + offset.

Theorem distinct_live_pages (base a b : nat) :
  a <> b -> virtual_page base a <> virtual_page base b.
Proof.
  unfold virtual_page. intros different equal.
  apply different. apply (proj1 (Nat.add_cancel_l a b base)). exact equal.
Qed.

(** A mapped handle may return to the unmapped state and map again
    without allocating a new child. A released handle cannot access RAM. *)
Theorem remap_preserves_capability :
  runs Frame (Map true :: CheckWord :: Unmap true :: Map true ::
              CheckWord :: Unmap true :: nil) Frame.
Proof.
  repeat (eapply next > [ constructor | simpl ]). apply done.
Qed.

Theorem access_requires_mapping (s t : slot) :
  step s CheckWord t -> s = Mapped /\ t = Mapped.
Proof. intro h. inversion h. split; reflexivity. Qed.
