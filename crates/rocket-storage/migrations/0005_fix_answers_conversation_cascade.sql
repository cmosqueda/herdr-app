-- Migration 0003 added `conversation_id` via ALTER TABLE ADD COLUMN, which silently
-- drops the ON DELETE cascade clause (a known drizzle-kit/SQLite limitation — only a
-- fresh CREATE TABLE applies FK actions correctly). The column ended up as a bare
-- `REFERENCES conversations(id)` with no ON DELETE, defaulting to NO ACTION, so deleting
-- a conversation with any answers failed with "FOREIGN KEY constraint failed" instead of
-- cascading. Rebuilding the table (preserving all existing rows) to get cascade applied.
PRAGMA foreign_keys=OFF;--> statement-breakpoint
CREATE TABLE `__new_answers` (
	`id` integer PRIMARY KEY AUTOINCREMENT NOT NULL,
	`project_id` integer NOT NULL,
	`conversation_id` integer,
	`question` text NOT NULL,
	`answer` text NOT NULL,
	`created_at` integer DEFAULT (unixepoch()) NOT NULL,
	FOREIGN KEY (`project_id`) REFERENCES `projects`(`id`) ON UPDATE no action ON DELETE cascade,
	FOREIGN KEY (`conversation_id`) REFERENCES `conversations`(`id`) ON UPDATE no action ON DELETE cascade
);
--> statement-breakpoint
INSERT INTO `__new_answers`(`id`, `project_id`, `conversation_id`, `question`, `answer`, `created_at`)
SELECT `id`, `project_id`, `conversation_id`, `question`, `answer`, `created_at` FROM `answers`;
--> statement-breakpoint
DROP TABLE `answers`;
--> statement-breakpoint
ALTER TABLE `__new_answers` RENAME TO `answers`;
--> statement-breakpoint
PRAGMA foreign_keys=ON;
