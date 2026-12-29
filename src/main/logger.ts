import fs from "fs";
import path from "path";
import { EventEmitter } from "events";
import { LogEntry } from "./types";

const MAX_LOG_SIZE_BYTES = 5 * 1024 * 1024;
const MAX_MEMORY_ENTRIES = 1000;

export class AppLogger extends EventEmitter {
  public readonly logFilePath: string;
  private readonly entries: LogEntry[] = [];

  constructor(logDir: string, fileName = "sync.log") {
    super();
    fs.mkdirSync(logDir, { recursive: true });
    this.logFilePath = path.join(logDir, fileName);
    this.loadExistingTail();
  }

  private loadExistingTail(): void {
    try {
      if (!fs.existsSync(this.logFilePath)) return;
      const content = fs.readFileSync(this.logFilePath, "utf-8");
      const lines = content.split(/\r?\n/).filter(Boolean).slice(-250);
      for (const line of lines) {
        const match = /^(\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}) \[(INFO|WARN|ERROR|DEBUG)\] (.*)$/.exec(line);
        if (match) {
          this.entries.push({
            timestamp: match[1],
            level: match[2] as LogEntry["level"],
            message: match[3],
          });
        } else {
          this.entries.push({
            timestamp: this.formatNow(),
            level: "INFO",
            message: line,
          });
        }
      }
    } catch {
      // Ignore read errors on startup
    }
  }

  private formatNow(): string {
    const d = new Date();
    const pad = (n: number) => String(n).padStart(2, "0");
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
  }

  private rotateIfNeeded(): void {
    try {
      if (!fs.existsSync(this.logFilePath)) return;
      const stat = fs.statSync(this.logFilePath);
      if (stat.size >= MAX_LOG_SIZE_BYTES) {
        const backup = `${this.logFilePath}.1`;
        if (fs.existsSync(backup)) {
          fs.unlinkSync(backup);
        }
        fs.renameSync(this.logFilePath, backup);
      }
    } catch {
      // Best-effort rotation
    }
  }

  public log(level: LogEntry["level"], message: string): void {
    const entry: LogEntry = {
      timestamp: this.formatNow(),
      level,
      message,
    };
    this.entries.push(entry);
    if (this.entries.length > MAX_MEMORY_ENTRIES) {
      this.entries.splice(0, this.entries.length - MAX_MEMORY_ENTRIES);
    }

    const line = `${entry.timestamp} [${entry.level}] ${entry.message}\n`;
    try {
      this.rotateIfNeeded();
      fs.appendFileSync(this.logFilePath, line, "utf-8");
    } catch {
      // Ignore disk write issues
    }
    this.emit("entry", entry);
  }

  public info(message: string): void {
    this.log("INFO", message);
  }

  public warn(message: string): void {
    this.log("WARN", message);
  }

  public error(message: string): void {
    this.log("ERROR", message);
  }

  public debug(message: string): void {
    this.log("DEBUG", message);
  }

  public getEntries(limit = 400): LogEntry[] {
    if (limit <= 0 || limit >= this.entries.length) {
      return [...this.entries];
    }
    return this.entries.slice(-limit);
  }

  public clear(): void {
    this.entries.length = 0;
    try {
      fs.writeFileSync(this.logFilePath, "", "utf-8");
    } catch {
      // Ignore
    }
  }
}
