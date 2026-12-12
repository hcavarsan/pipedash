import { Box, Group, Stack, Text, UnstyledButton } from '@mantine/core'
import { type ReactNode, useState } from 'react'
import { FillScrollArea } from '../../../components/common/FillScrollArea'
import { QueryBoundary } from '../../../components/common/QueryBoundary'
import { useRunLogsSearch } from '../../../queries/useRunLogQueries'
import type { LogSearchQuery, RunLogSearch, RunLogSearchJob } from '../../../types/logs'
import { newSessionId } from '../../logs/lib/logActions'

interface RunSearchJobListProps {
  pipelineId: string
  runNumber: number
  query: LogSearchQuery
  selectedId: string | null
  onSelect: (id: string) => void
}

const plural = (count: number, one: string, many: string) => `${count} ${count === 1 ? one : many}`

function RunSearchJobRow({
  job,
  selected,
  onSelect,
}: {
  job: RunLogSearchJob
  selected: boolean
  onSelect: (id: string) => void
}): ReactNode {
  return (
    <UnstyledButton
      className="interactive-surface"
      w="100%"
      px="xs"
      py="xs"
      bdrs="sm"
      aria-current={selected ? 'true' : undefined}
      style={selected ? { backgroundColor: 'var(--mantine-color-blue-light)' } : undefined}
      onClick={() => onSelect(job.node_id)}
    >
      <Group gap="xs" wrap="nowrap">
        <Text size="sm" truncate flex={1} miw={0}>
          {job.name}
        </Text>
        <Text size="xs" c="dimmed" style={{ fontVariantNumeric: 'tabular-nums' }}>
          {plural(job.total, 'match', 'matches')}
          {job.capped ? '+' : ''}
        </Text>
      </Group>
    </UnstyledButton>
  )
}

function RunSearchResults({
  result,
  selectedId,
  onSelect,
}: { result: RunLogSearch } & Pick<RunSearchJobListProps, 'selectedId' | 'onSelect'>): ReactNode {
  return (
    <Stack gap={0}>
      {result.jobs.map((job) => (
        <RunSearchJobRow key={job.node_id} job={job} selected={job.node_id === selectedId} onSelect={onSelect} />
      ))}
      {result.jobs.length === 0 && result.loading === 0 && (
        <Text size="sm" c="dimmed" p="xs">
          No job prints this text
        </Text>
      )}
      {result.loading > 0 && (
        <Text size="xs" c="dimmed" p="xs">
          Downloading {plural(result.loading, 'more job log', 'more job logs')}…
        </Text>
      )}
      {result.unavailable > 0 && (
        <Text size="xs" c="dimmed" p="xs">
          Couldn't search {plural(result.unavailable, 'job', 'jobs')}
        </Text>
      )}
    </Stack>
  )
}

export function RunSearchJobList({
  pipelineId,
  runNumber,
  query,
  selectedId,
  onSelect,
}: RunSearchJobListProps): ReactNode {
  const [sessionId] = useState(newSessionId)
  const search = useRunLogsSearch(pipelineId, runNumber, sessionId, query)

  return (
    <FillScrollArea w={260} style={{ flex: 'none', borderRight: '1px solid var(--mantine-color-default-border)' }}>
      <Box component="nav" aria-label="Jobs with matches" p="xs">
        {query.text === '' ? (
          <Text size="sm" c="dimmed" p="xs">
            Type in the search box to look through every job
          </Text>
        ) : (
          <QueryBoundary
            query={search}
            loading="Searching all jobs…"
            failure="Couldn't search the jobs"
            variant="compact"
          >
            {(result) => <RunSearchResults result={result} selectedId={selectedId} onSelect={onSelect} />}
          </QueryBoundary>
        )}
      </Box>
    </FillScrollArea>
  )
}
