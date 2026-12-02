ALTER TABLE `documents` ADD `q_value` real DEFAULT 0.5 NOT NULL;--> statement-breakpoint
ALTER TABLE `documents` ADD `access_count` integer DEFAULT 0 NOT NULL;