export enum Level {
  Low,
  High,
}

interface Options {
  level?: Level;
  name: string;
}

export class Greeter {
  private readonly greeting: string = 'hello';
  constructor(private options: Options) {}

  greet(): string {
    const level = this.options.level ?? Level.Low;
    if (level === Level.High) {
      return `${this.greeting.toUpperCase()} ${this.options.name}`;
    }
    return `${this.greeting} ${this.options.name}`;
  }

  async later(): Promise<string> {
    await Promise.resolve();
    return this.greet();
  }
}

export function unusedHelper(values: number[]): number {
  let total = 0;
  for (const value of values) {
    total += value;
  }
  return total;
}
