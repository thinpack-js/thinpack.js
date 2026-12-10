declare function compileDynamic(body: string): void;
declare function dynamicNumber(input: number): number;

const body = process.argv[2];
let value = 42;

if (body) {
    compileDynamic(body);
    value = dynamicNumber(value);
}

console.log(value);
