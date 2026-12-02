ALTER TABLE `orchestrators` ADD `isolate` integer DEFAULT false NOT NULL;--> statement-breakpoint
ALTER TABLE `orchestrators` ADD `worktree_path` text;--> statement-breakpoint
ALTER TABLE `orchestrators` ADD `branch` text;