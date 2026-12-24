package roflmarket

import (
	"testing"

	"github.com/stretchr/testify/require"

	"github.com/oasisprotocol/oasis-core/go/common/cbor"
)

func TestInstanceAcceptAdminGeneration(t *testing.T) {
	var body InstanceAcceptAdmin
	var fields map[string]any
	require.NoError(t, cbor.Unmarshal(cbor.Marshal(body), &fields))
	require.NotContains(t, fields, "expected_deployment_generation")

	// An explicit zero must not be encoded like an omitted generation.
	body.ExpectedDeploymentGeneration = new(uint64)
	require.NoError(t, cbor.Unmarshal(cbor.Marshal(body), &fields))
	require.Equal(t, uint64(0), fields["expected_deployment_generation"])
}
