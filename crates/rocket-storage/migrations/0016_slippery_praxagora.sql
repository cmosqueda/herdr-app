CREATE TABLE `orchestrators` (
	`id` integer PRIMARY KEY AUTOINCREMENT NOT NULL,
	`project_id` integer NOT NULL,
	`name` text NOT NULL,
	`goal` text DEFAULT '' NOT NULL,
	`autonomy` text DEFAULT 'gated' NOT NULL,
	`status` text DEFAULT 'draft' NOT NULL,
	`agents` text DEFAULT '[]' NOT NULL,
	`tab_id` integer,
	`created_at` integer NOT NULL,
	`updated_at` integer NOT NULL,
	FOREIGN KEY (`project_id`) REFERENCES `projects`(`id`) ON UPDATE no action ON DELETE cascade,
	FOREIGN KEY (`tab_id`) REFERENCES `tabs`(`id`) ON UPDATE no action ON DELETE set null
);
--> statement-breakpoint
ALTER TABLE `tasks` ADD `orchestrator_id` integer REFERENCES orchestrators(id) ON DELETE cascade;