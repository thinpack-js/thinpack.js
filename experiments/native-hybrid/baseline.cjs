const body = process.argv[2];
console.log(body ? new Function("x", body)(42) : 42);
