import { Box, Select } from '@mantine/core'
import { type ReactNode, type Ref, useMemo, useState } from 'react'
import { EmptyState } from '../../../components/common/EmptyState'
import { ErrorState } from '../../../components/common/ErrorState'
import { LoadingState } from '../../../components/common/LoadingState'
import { useRunLogTree } from '../../../queries/useRunLogQueries'
import type { LogSearchQuery } from '../../../types/logs'
import { LogViewer } from '../../logs/components/LogViewer'
import type { LogViewerHandle } from '../../logs/lib/logViewerTypes'
import { jobSelectData } from '../lib/logTree'
import { LogJobList } from './LogJobList'
import { RerunJobBar } from './RerunJobBar'
import { RunSearchJobList } from './RunSearchJobList'

interface RunLogsPanelProps {
  pipelineId: string
  pipelineName: string
  runNumber: number
  providerName: string
  providerType: string
  narrow: boolean
  viewerRef: Ref<LogViewerHandle>
}

export const RunLogsPanel = ({
  pipelineId,
  pipelineName,
  runNumber,
  providerName,
  providerType,
  narrow,
  viewerRef,
}: RunLogsPanelProps): ReactNode => {
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [runQuery, setRunQuery] = useState<LogSearchQuery | null>(null)
  const { data: tree, isLoading, error, refetch, isFetching } = useRunLogTree(pipelineId, runNumber, true)

  const selectData = useMemo(() => (tree ? jobSelectData(tree) : []), [tree])

  if (isLoading) {
    return <LoadingState message="Loading jobs…" />
  }

  if (!tree) {
    return <ErrorState title="Couldn't load jobs" error={error} onRetry={() => refetch()} retrying={isFetching} />
  }

  const failure = error ? (
    <ErrorState title="Couldn't load jobs" error={error} onRetry={() => refetch()} retrying={isFetching} />
  ) : null
  const node =
    tree.nodes.find((n) => n.id === selectedId && n.log !== null) ??
    tree.nodes.find((n) => n.id === tree.default_node_id && n.log !== null)

  if (!node) {
    return (
      <>
        {failure}
        <EmptyState title="This run has no jobs yet" description="Jobs appear here once the provider starts them." />
      </>
    )
  }

  const viewer = (
    <LogViewer
      ref={viewerRef}
      pipelineId={pipelineId}
      pipelineName={pipelineName}
      runNumber={runNumber}
      node={node}
      steps={tree.nodes.filter((n) => n.parent_id === node.id && n.kind === 'step')}
      variant={narrow ? 'narrow' : 'desktop'}
      providerName={providerName}
      runSearch={narrow ? undefined : { query: runQuery, onChange: setRunQuery }}
    />
  )

  const rerunBar = <RerunJobBar pipelineId={pipelineId} runNumber={runNumber} providerType={providerType} node={node} />

  const body = narrow ? (
    <Box display="flex" flex={1} mih={0} style={{ flexDirection: 'column' }}>
      <Box p="sm" flex="none">
        <Select
          aria-label="Job"
          data={selectData}
          value={node.id}
          limit={50}
          searchable
          allowDeselect={false}
          onChange={(value) => setSelectedId(value)}
        />
      </Box>
      <Box flex={1} mih={0} display="flex" style={{ flexDirection: 'column' }}>
        {rerunBar}
        {viewer}
      </Box>
    </Box>
  ) : (
    <Box display="flex" flex={1} mih={0}>
      {runQuery ? (
        <RunSearchJobList
          pipelineId={pipelineId}
          runNumber={runNumber}
          query={runQuery}
          selectedId={node.id}
          onSelect={setSelectedId}
        />
      ) : (
        <LogJobList tree={tree} selectedId={node.id} onSelect={setSelectedId} />
      )}
      <Box flex={1} miw={0} mih={0} display="flex" style={{ flexDirection: 'column' }}>
        {rerunBar}
        {viewer}
      </Box>
    </Box>
  )

  return failure ? (
    <Box display="flex" flex={1} mih={0} style={{ flexDirection: 'column' }}>
      {failure}
      {body}
    </Box>
  ) : (
    body
  )
}
