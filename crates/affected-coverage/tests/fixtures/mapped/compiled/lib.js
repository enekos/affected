"use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.Greeter = exports.Level = void 0;
exports.unusedHelper = unusedHelper;
var Level;
(function (Level) {
    Level[Level["Low"] = 0] = "Low";
    Level[Level["High"] = 1] = "High";
})(Level || (exports.Level = Level = {}));
class Greeter {
    constructor(options) {
        this.options = options;
        this.greeting = 'hello';
    }
    greet() {
        var _a;
        const level = (_a = this.options.level) !== null && _a !== void 0 ? _a : Level.Low;
        if (level === Level.High) {
            return `${this.greeting.toUpperCase()} ${this.options.name}`;
        }
        return `${this.greeting} ${this.options.name}`;
    }
    async later() {
        await Promise.resolve();
        return this.greet();
    }
}
exports.Greeter = Greeter;
function unusedHelper(values) {
    let total = 0;
    for (const value of values) {
        total += value;
    }
    return total;
}
//# sourceMappingURL=lib.js.map