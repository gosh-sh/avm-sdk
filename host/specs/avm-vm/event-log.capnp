@0xd8f0b8f5c9f2a111;

struct AvmEventLog {
  events @0 :List(Data);
}

struct AvmEvent {
  srcDapp     @0 :Data;    # exactly 32 bytes
  srcAccount  @1 :Data;    # exactly 32 bytes
  txHash      @2 :Data;    # exactly 32 bytes
  lt          @3 :UInt64;
  time        @4 :UInt32;
  seq         @5 :UInt32;

  kind        @6 :EventKind;
  eventClass  @7 :UInt64;
  eventName   @8 :Text;

  topics      @9 :List(Data);
  fields      @10 :List(EventField);
}

enum EventKind {
  external @0;
  internal @1;
}

struct EventField {
  name  @0 :Text;
  value @1 :EventValue;
}

struct EventValue {
  union {
    nullValue @0 :Void;
    boolValue @1 :Bool;
    u64Value  @2 :UInt64;
    i64Value  @3 :Int64;
    u128Value @4 :UInt128;
    i128Value @5 :Int128;
    textValue @6 :Text;
    dataValue @7 :Data;
    address   @8 :AccountAddress;
  }
}

struct UInt128 {
  lo @0 :UInt64;
  hi @1 :UInt64;
}

struct Int128 {
  lo @0 :UInt64;
  hi @1 :Int64;
}

struct AccountAddress {
  dappId    @0 :Data; # exactly 32 bytes
  accountId @1 :Data; # exactly 32 bytes
}
