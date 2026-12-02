CREATE TABLE `conversations` (
	`id` integer PRIMARY KEY AUTOINCREMENT NOT NULL,
	`project_id` integer NOT NULL,
	`title` text NOT NULL,
	`created_at` integer NOT NULL,
	`updated_at` integer NOT NULL,
	FOREIGN KEY (`project_id`) REFERENCES `projects`(`id`) ON UPDATE no action ON DELETE cascade
);
--> statement-breakpoint
PRAGMA foreign_keys=OFF;--> statement-breakpoint
CREATE TABLE `__new_answer_citations` (
	`id` integer PRIMARY KEY AUTOINCREMENT NOT NULL,
	`answer_id` integer NOT NULL,
	`chunk_id` integer,
	`document_id` integer,
	`document_title` text NOT NULL,
	`document_path` text NOT NULL,
	`heading_path` text NOT NULL,
	FOREIGN KEY (`answer_id`) REFERENCES `answers`(`id`) ON UPDATE no action ON DELETE cascade,
	FOREIGN KEY (`chunk_id`) REFERENCES `chunks`(`id`) ON UPDATE no action ON DELETE set null,
	FOREIGN KEY (`document_id`) REFERENCES `documents`(`id`) ON UPDATE no action ON DELETE set null
);
--> statement-breakpoint
-- The old answer_citations rows have no document_title/document_path/heading_path to copy
-- (those columns are new) and no conversation to belong to either — this is all disposable
-- test/verification data from before Ask History existed, so it's dropped rather than
-- carried forward in a broken shape.
DELETE FROM `answers`;--> statement-breakpoint
DROP TABLE `answer_citations`;--> statement-breakpoint
ALTER TABLE `__new_answer_citations` RENAME TO `answer_citations`;--> statement-breakpoint
PRAGMA foreign_keys=ON;--> statement-breakpoint
ALTER TABLE `answers` ADD `conversation_id` integer REFERENCES conversations(id);