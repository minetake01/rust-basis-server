// Unbounded proofs about crates/basis-protocol/src/lz4.rs and the sequence ring of reliable.rs.
type byte = x: int | 0 <= x < 256
datatype Option<T> = None | Some(v: T)

function EncLen(n: nat): seq<byte> { if n >= 255 then [255] + EncLen(n - 255) else [n] }
function DecLen(b: seq<byte>, i: nat, acc: nat): Option<(nat, nat)>
  requires i <= |b| decreases |b| - i
{ if i == |b| then None else if b[i] != 255 then Some((i + 1, acc + b[i])) else DecLen(b, i + 1, acc + 255) }

lemma LenRoundTrip(b: seq<byte>, i: nat, n: nat, acc: nat)
  requires i + |EncLen(n)| <= |b| && b[i .. i + |EncLen(n)|] == EncLen(n)
  ensures DecLen(b, i, acc) == Some((i + |EncLen(n)|, acc + n))
  decreases n
{
  var e := EncLen(n);
  assert b[i] == b[i .. i + |e|][0] == e[0];
  if n >= 255 {
    assert e[1..] == EncLen(n - 255);
    assert b[i + 1 .. i + 1 + |EncLen(n - 255)|] == b[i .. i + |e|][1..];
    LenRoundTrip(b, i + 1, n - 255, acc + 255);
  }
}

function Encode(x: seq<byte>): seq<byte> {
  [(if |x| < 15 then |x| else 15) * 16] + (if |x| >= 15 then EncLen(|x| - 15) else []) + x
}

method ReadLen(b: seq<byte>, i0: nat, start: nat) returns (r: Option<(nat, nat)>)
  requires i0 <= |b|
  ensures r == DecLen(b, i0, start)
  ensures r.Some? ==> i0 < r.v.0 <= |b| && r.v.1 <= start + 255 * (|b| - i0)
{
  var i: nat, len: nat := i0, start;
  while i < |b|
    invariant i0 <= i <= |b| && len == start + 255 * (i - i0)
    invariant DecLen(b, i, len) == DecLen(b, i0, start)
    decreases |b| - i
  {
    var add: nat := b[i];
    i := i + 1; len := len + add;
    if add != 255 { return Some((i, len)); }
  }
  return None;
}

method {:isolate_assertions} Decode(b: seq<byte>, max: nat, ghost x: seq<byte>) returns (r: Option<seq<byte>>)
  ensures r.Some? ==> |r.v| <= max
  ensures b == Encode(x) && |x| <= max ==> r == Some(x) // x is an arbitrary ghost, so this holds for every x
{
  var out: seq<byte> := [];
  var i: nat := 0;
  ghost var first := true;
  while i < |b|
    invariant 0 <= i <= |b| && |out| <= max
    invariant first ==> i == 0 && out == []
    invariant !first ==> b != Encode(x)
    decreases |b| - i
  {
    var token: nat := b[i];
    i := i + 1;
    var lit: nat := token / 16;
    if lit == 15 {
      var l := ReadLen(b, i, 15);
      if first && b == Encode(x) {
        assert b[0] == Encode(x)[0];
        assert b[1 .. 1 + |EncLen(|x| - 15)|] == EncLen(|x| - 15);
        LenRoundTrip(b, 1, |x| - 15, 15);
      }
      if l.None? { return None; }
      i, lit := l.v.0, l.v.1;
    }
    if first && b == Encode(x) {
      assert b[0] == Encode(x)[0];
      assert lit == |x| && i + lit == |b| && b[i .. i + lit] == x;
    }
    if i + lit > |b| || |out| + lit > max { return None; }
    if first && b == Encode(x) { assert out + b[i .. i + lit] == x; }
    out := out + b[i .. i + lit];
    if first && b == Encode(x) { assert out == x; }
    i := i + lit;
    if i == |b| { return Some(out); }
    first := false;
    if i + 2 > |b| { return None; }
    var lo: nat, hi: nat := b[i], b[i + 1]; var offset: nat := lo + 256 * hi;
    i := i + 2;
    if offset == 0 || offset > |out| { return None; }
    var m: nat := token % 16;
    if m == 15 {
      var l := ReadLen(b, i, 15);
      if l.None? { return None; }
      i, m := l.v.0, l.v.1;
    }
    m := m + 4;
    if |out| + m > max { return None; }
    var start := |out| - offset;
    var k := 0;
    while k < m
      invariant 0 <= k <= m && |out| == start + offset + k && |out| <= max
    { out := out + [out[start + k]]; k := k + 1; }
  }
  return Some(out);
}

const MAX := 32768
const HALF := 16384
function Relative(n: int, e: int): int { (n - e + MAX + HALF) % MAX - HALF }
function Advance(s: int, n: int): int { (s + n) % MAX }
lemma RingRoundTrip(s: int, k: int)
  requires 0 <= s < MAX && -HALF <= k < HALF
  ensures Relative((s + k + MAX) % MAX, s) == k
{}
// An in-window sequence maps to a distinct slot, so one ack bit never stands for two packets.
lemma SlotsDistinct(s: int, a: int, b: int)
  requires 0 <= s < MAX && 0 <= a < b < 128
  ensures Advance(s, a) % 128 != Advance(s, b) % 128
{ assert MAX == 256 * 128; assert Advance(s, a) % 128 == (s + a) % 128; assert Advance(s, b) % 128 == (s + b) % 128; }