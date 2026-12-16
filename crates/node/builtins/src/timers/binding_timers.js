// `util.throttle`'s token math needs a monotonic clock: a wall-clock step
// would skew the schedule and could not be mocked away.
// `op_thinpack_monotonic_now_ms` is registered by ambient `thinpack_io`.
const { op_thinpack_monotonic_now_ms } = globalThis.__thinpack.core.ops;

module.exports = {
  getLibuvNow: () => Math.round(op_thinpack_monotonic_now_ms()),
};
